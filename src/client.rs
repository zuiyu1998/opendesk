//! 客户端会话：连接、握手、TOFU 校验、接收并解码帧、心跳与自动重连。

use anyhow::Result;
use std::io::ErrorKind;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Sender, TrySendError};

use crate::config::{Store, hex_encode};
use crate::decode::{self, DecodedFrame};
use crate::encode::EncodedStrip;
use crate::protocol::{
    self, ClientMsg, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_server, read_message,
    write_message,
};

/// 客户端连接参数。
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub addr: String,
    pub token: String,
    /// 忽略已固定的主机身份并重新固定（`--reset-pin`）
    pub reset_pin: bool,
}

/// 客户端向 UI 上报的事件。
pub enum ClientEvent {
    Connecting {
        attempt: u32,
    },
    Connected {
        server_id: [u8; 32],
        session_id: u64,
    },
    Frame(Box<DecodedFrame>),
    Stats {
        fps: f32,
        mbps: f32,
        rtt_ms: f32,
        decode_ms: f32,
    },
    Disconnected {
        reason: String,
        will_retry: bool,
    },
}

/// 连接错误：致命错误不重试，可重试错误进入退避重连。
#[derive(Debug)]
pub enum ConnectError {
    Fatal(String),
    Retry(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fatal(msg) | Self::Retry(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for ConnectError {}

const MAX_ATTEMPTS: u32 = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PING_INTERVAL: Duration = Duration::from_secs(5);
const STATS_INTERVAL: Duration = Duration::from_millis(500);

/// 启动客户端线程：自动重连最多 5 次，退避 1/2/4/8/10 s。
pub fn spawn(
    config: ClientConfig,
    events: Sender<ClientEvent>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("opendesk-client".into())
        .spawn(move || {
            let store = match Store::default_store() {
                Ok(store) => store,
                Err(err) => {
                    let _ = events.send(ClientEvent::Disconnected {
                        reason: format!("无法初始化配置目录: {err:#}"),
                        will_retry: false,
                    });
                    return;
                }
            };

            let mut attempt = 0u32;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let _ = events.send(ClientEvent::Connecting { attempt });

                match connect_once(&config, &store, &events, &stop) {
                    Ok(()) => {
                        let _ = events.send(ClientEvent::Disconnected {
                            reason: "已断开".into(),
                            will_retry: false,
                        });
                        return;
                    }
                    Err(ConnectError::Fatal(reason)) => {
                        let _ = events.send(ClientEvent::Disconnected {
                            reason,
                            will_retry: false,
                        });
                        return;
                    }
                    Err(ConnectError::Retry(reason)) => {
                        let will_retry = attempt < MAX_ATTEMPTS && !stop.load(Ordering::Relaxed);
                        let _ = events.send(ClientEvent::Disconnected { reason, will_retry });
                        if !will_retry {
                            return;
                        }
                        attempt += 1;
                        let delay = match attempt {
                            1 => 1,
                            2 => 2,
                            3 => 4,
                            4 => 8,
                            _ => 10,
                        };
                        // 分片睡眠，保证 F12 能及时打断
                        let deadline = Instant::now() + Duration::from_secs(delay);
                        while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
            }
        })
        .expect("无法创建客户端线程")
}

/// 单次连接与串流（不含重连），供测试与 `spawn` 复用。
pub fn connect_once(
    config: &ClientConfig,
    store: &Store,
    events: &Sender<ClientEvent>,
    stop: &Arc<AtomicBool>,
) -> Result<(), ConnectError> {
    let mut stream = connect_tcp(&config.addr)?;
    stream
        .set_nodelay(true)
        .map_err(|err| ConnectError::Retry(format!("设置 TCP_NODELAY 失败: {err}")))?;
    stream
        .set_write_timeout(Some(CONNECT_TIMEOUT))
        .map_err(|err| ConnectError::Retry(format!("设置写超时失败: {err}")))?;
    stream
        .set_read_timeout(Some(CONNECT_TIMEOUT))
        .map_err(|err| ConnectError::Retry(format!("设置读超时失败: {err}")))?;

    // ---- 握手 ----
    let hello = ClientMsg::Hello {
        version: PROTOCOL_VERSION,
        token: config.token.clone(),
    };
    write_message(&mut stream, &protocol::encode_client(&hello))
        .map_err(|err| ConnectError::Retry(format!("发送 Hello 失败: {err:#}")))?;

    let payload = read_message(&mut stream)
        .map_err(|err| ConnectError::Retry(format!("读取 Welcome 失败: {err:#}")))?;
    let welcome = decode_server(&payload)
        .map_err(|err| ConnectError::Fatal(format!("解析 Welcome 失败: {err:#}")))?;

    let (server_id, session_id) = match welcome {
        ServerMsg::Welcome {
            version,
            session_id,
            server_id,
            ..
        } => {
            if version != PROTOCOL_VERSION {
                return Err(ConnectError::Fatal(format!(
                    "协议版本不匹配：主机 {version}，客户端 {PROTOCOL_VERSION}"
                )));
            }
            (server_id, session_id)
        }
        ServerMsg::Error { code, message } => {
            let hint = match code {
                ErrorCode::Unauthorized => "（请检查 --token）",
                ErrorCode::VersionMismatch => "（请升级客户端或主机）",
                _ => "",
            };
            return Err(ConnectError::Fatal(format!(
                "主机拒绝连接: {message}{hint}"
            )));
        }
        other => {
            return Err(ConnectError::Fatal(format!(
                "握手阶段收到意外消息: {other:?}"
            )));
        }
    };

    // ---- TOFU：固定主机身份 ----
    match store.load_pin(&config.addr) {
        Ok(Some(pin)) if pin == server_id => {}
        Ok(Some(pin)) if config.reset_pin => {
            store
                .store_pin(&config.addr, server_id)
                .map_err(|err| ConnectError::Fatal(format!("更新主机身份失败: {err:#}")))?;
            println!(
                "[client] 已重置主机身份固定: {} -> {}",
                hex_encode(&pin),
                hex_encode(&server_id)
            );
        }
        Ok(Some(pin)) => {
            return Err(ConnectError::Fatal(format!(
                "主机身份与已记录的不一致（{} != {}）。若确认是主机重装或重置，请使用 --reset-pin",
                hex_encode(&pin),
                hex_encode(&server_id)
            )));
        }
        Ok(None) => {
            store
                .store_pin(&config.addr, server_id)
                .map_err(|err| ConnectError::Fatal(format!("记录主机身份失败: {err:#}")))?;
        }
        Err(err) => {
            return Err(ConnectError::Fatal(format!(
                "读取主机身份记录失败: {err:#}"
            )));
        }
    }

    let _ = events.send(ClientEvent::Connected {
        server_id,
        session_id,
    });

    stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .map_err(|err| ConnectError::Retry(format!("设置读超时失败: {err}")))?;

    // ---- 接收循环 ----
    let mut ping_seq = 0u32;
    let mut last_ping = Instant::now();
    let mut last_rtt_ms = 0.0f32;
    let mut stats_window = Instant::now();
    let mut window_frames = 0u32;
    let mut window_bytes = 0u64;
    let mut last_decode_ms = 0.0f32;

    loop {
        if stop.load(Ordering::Relaxed) {
            let bye = ClientMsg::Bye {
                reason: "用户断开".into(),
            };
            let _ = write_message(&mut stream, &protocol::encode_client(&bye));
            return Ok(());
        }

        if last_ping.elapsed() >= PING_INTERVAL {
            ping_seq = ping_seq.wrapping_add(1);
            let ping = ClientMsg::Ping { seq: ping_seq };
            if let Err(err) = write_message(&mut stream, &protocol::encode_client(&ping)) {
                return Err(ConnectError::Retry(format!("发送 Ping 失败: {err:#}")));
            }
            last_ping = Instant::now();
        }

        match read_message(&mut stream) {
            Ok(payload) => {
                window_bytes += payload.len() as u64 + 4;
                let msg = decode_server(&payload)
                    .map_err(|err| ConnectError::Retry(format!("解析消息失败: {err:#}")))?;
                match msg {
                    ServerMsg::FrameBegin {
                        frame_id,
                        width,
                        height,
                        strips,
                        encode_ms,
                        ..
                    } => {
                        let frame = read_frame(
                            &mut stream,
                            frame_id,
                            width,
                            height,
                            strips,
                            encode_ms,
                            &mut window_bytes,
                        )?;
                        match decode::decode(frame) {
                            Ok(decoded) => {
                                last_decode_ms = decoded.decode_ms;
                                window_frames += 1;
                                if let Err(TrySendError::Full(_)) =
                                    events.try_send(ClientEvent::Frame(Box::new(decoded)))
                                {
                                    // UI 落后时丢弃该帧，保持低延迟
                                }
                            }
                            Err(err) => {
                                eprintln!("[client] 解码失败: {err:#}");
                            }
                        }
                    }
                    ServerMsg::Pong { seq: _ } => {
                        last_rtt_ms = last_ping.elapsed().as_secs_f32() * 1000.0;
                    }
                    ServerMsg::Stats { .. } => {}
                    ServerMsg::Error { code, message } => {
                        return Err(ConnectError::Fatal(format!("主机错误 {code:?}: {message}")));
                    }
                    other => {
                        return Err(ConnectError::Retry(format!("收到意外消息: {other:?}")));
                    }
                }
            }
            Err(err) => {
                if let Some(io_err) = err.downcast_ref::<std::io::Error>()
                    && matches!(io_err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
                {
                    // 读超时：继续等待，顺带检查 stop 与心跳
                } else {
                    return Err(ConnectError::Retry(format!("读取失败: {err:#}")));
                }
            }
        }

        if stats_window.elapsed() >= STATS_INTERVAL {
            let elapsed = stats_window.elapsed().as_secs_f32();
            let fps = window_frames as f32 / elapsed;
            let mbps = (window_bytes as f32 * 8.0) / 1_000_000.0 / elapsed;
            let _ = events.try_send(ClientEvent::Stats {
                fps,
                mbps,
                rtt_ms: last_rtt_ms,
                decode_ms: last_decode_ms,
            });
            window_frames = 0;
            window_bytes = 0;
            stats_window = Instant::now();
        }
    }
}

fn connect_tcp(addr: &str) -> Result<TcpStream, ConnectError> {
    let addrs: Vec<SocketAddr> = addr
        .to_socket_addrs()
        .map_err(|err| ConnectError::Retry(format!("解析地址 {addr} 失败: {err}")))?
        .collect();
    if addrs.is_empty() {
        return Err(ConnectError::Retry(format!("地址 {addr} 没有可用的 IP")));
    }
    let mut last_err = None;
    for socket_addr in addrs {
        match TcpStream::connect_timeout(&socket_addr, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(ConnectError::Retry(format!(
        "连接 {addr} 失败: {}",
        last_err
            .map(|err| err.to_string())
            .unwrap_or_else(|| "未知错误".into())
    )))
}

fn read_frame(
    stream: &mut TcpStream,
    frame_id: u32,
    width: u32,
    height: u32,
    strips: u16,
    encode_ms: u16,
    window_bytes: &mut u64,
) -> Result<crate::encode::EncodedFrame, ConnectError> {
    let mut collected = Vec::with_capacity(strips as usize);
    let mut total = 0usize;
    loop {
        let payload = read_message(stream)
            .map_err(|err| ConnectError::Retry(format!("读取条纹失败: {err:#}")))?;
        *window_bytes += payload.len() as u64 + 4;
        match decode_server(&payload)
            .map_err(|err| ConnectError::Retry(format!("解析条纹失败: {err:#}")))?
        {
            ServerMsg::Strip {
                frame_id: strip_frame,
                index: _,
                y,
                height: strip_height,
                data,
            } => {
                if strip_frame != frame_id {
                    return Err(ConnectError::Retry(format!(
                        "条纹帧号 {strip_frame} 与帧 {frame_id} 不一致"
                    )));
                }
                total += data.len();
                if total > 64 * 1024 * 1024 {
                    return Err(ConnectError::Retry("单帧数据超过 64 MiB".into()));
                }
                collected.push(EncodedStrip {
                    y,
                    height: strip_height,
                    data,
                    convert_ms: 0.0,
                    jpeg_ms: 0.0,
                });
                if collected.len() > strips as usize {
                    return Err(ConnectError::Retry("条纹数量超过声明值".into()));
                }
            }
            ServerMsg::FrameEnd { frame_id: end_id } if end_id == frame_id => {
                if collected.is_empty() {
                    return Err(ConnectError::Retry("帧没有条纹数据".into()));
                }
                return Ok(crate::encode::EncodedFrame {
                    id: frame_id,
                    width,
                    height,
                    strips: collected,
                    captured_at: Instant::now(),
                    capture_ms: 0.0,
                    encode_ms: encode_ms as f32,
                });
            }
            other => {
                return Err(ConnectError::Retry(format!("帧内收到意外消息: {other:?}")));
            }
        }
    }
}
