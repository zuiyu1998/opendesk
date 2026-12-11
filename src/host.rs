//! 主机会话：监听 TCP，认证握手后持续发送编码帧。
//!
//! 线程结构（与 `docs/architecture.md` 第 5.1 节一致）：
//! - 当前线程：读握手、发送帧、每秒发 Stats；
//! - 读线程：处理 Ping → Pong、Bye；
//! - 捕获线程：GDI/合成画面 → 有界通道(1)；
//! - 编码线程：条纹并行 JPEG → 有界通道(2)。

use std::collections::HashMap;
use std::io::{ErrorKind, Write};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};

use crate::capture::{self, Frame, FrameSource, SourceKind};
use crate::config::{self, Store, constant_time_eq, hex_encode};
use crate::encode::{self, EncodedFrame};
use crate::pipeline::PipelineConfig;
use crate::protocol::{
    self, ClientMsg, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_client, encode_server,
    read_message, write_message,
};

/// 主机运行参数。
#[derive(Debug, Clone)]
pub struct HostConfig {
    pub bind: String,
    pub port: u16,
    pub source: SourceKind,
    pub pipeline: PipelineConfig,
    /// 是否要求客户端提供配对令牌
    pub require_auth: bool,
    /// 是否真正注入输入（集成测试关闭，避免影响真实桌面）
    pub inject: bool,
    /// 为 `None` 时使用（或生成）默认令牌文件
    pub token: Option<String>,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0".into(),
            port: protocol::DEFAULT_PORT,
            source: SourceKind::Display(0),
            pipeline: PipelineConfig::default(),
            require_auth: true,
            inject: true,
            token: None,
        }
    }
}

/// 认证失败限速：同一 IP 在 60 s 内失败 3 次后，拒绝 60 s。
#[derive(Clone, Default)]
pub struct AuthLimiter {
    attempts: Arc<Mutex<HashMap<IpAddr, (u32, Instant)>>>,
}

impl AuthLimiter {
    /// 该 IP 是否处于封禁窗口。
    pub fn blocked(&self, ip: IpAddr) -> bool {
        let Ok(map) = self.attempts.lock() else {
            return false;
        };
        match map.get(&ip) {
            Some((count, since)) => *count >= 3 && since.elapsed() < Duration::from_secs(60),
            None => false,
        }
    }

    fn record_failure(&self, ip: IpAddr) {
        let Ok(mut map) = self.attempts.lock() else {
            return;
        };
        let entry = map.entry(ip).or_insert((0, Instant::now()));
        if entry.1.elapsed() >= Duration::from_secs(60) {
            *entry = (0, Instant::now());
        }
        entry.0 += 1;
    }

    fn record_success(&self, ip: IpAddr) {
        if let Ok(mut map) = self.attempts.lock() {
            map.remove(&ip);
        }
    }
}

/// 启动主机服务（阻塞）。
pub fn run(config: HostConfig) -> Result<()> {
    let store = Store::default_store()?;
    let token = if config.require_auth {
        match &config.token {
            Some(token) => token.clone(),
            None => store.token()?,
        }
    } else {
        String::new()
    };
    let server_id = store.server_id()?;

    let listener = TcpListener::bind((config.bind.as_str(), config.port))
        .with_context(|| format!("无法监听 {}:{}", config.bind, config.port))?;
    let limiter = AuthLimiter::default();
    println!("opendesk host 监听 {}:{}", config.bind, config.port);
    println!("主机身份: {}", hex_encode(&server_id));
    if config.require_auth {
        match config.token {
            Some(_) => println!("认证: 使用 --token 指定的令牌"),
            None => println!("配对令牌: {token}"),
        }
    } else {
        println!("认证: 已关闭（仅限回环地址）");
    }
    println!("等待客户端连接（Ctrl+C 退出）…");

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let peer = stream
                    .peer_addr()
                    .map(|addr| addr.to_string())
                    .unwrap_or_else(|_| "未知".into());
                println!("[host] 客户端连接: {peer}");
                match serve_connection(stream, &config, &token, server_id, &limiter) {
                    Ok(()) => println!("[host] 会话结束: {peer}"),
                    Err(err) => eprintln!("[host] 会话异常结束: {err:#}"),
                }
            }
            Err(err) => eprintln!("[host] accept 失败: {err}"),
        }
    }
    Ok(())
}

/// 处理单个客户端连接（握手 + 串流），供 `run` 与集成测试使用。
pub fn serve_connection(
    mut stream: TcpStream,
    config: &HostConfig,
    token: &str,
    server_id: [u8; 32],
    limiter: &AuthLimiter,
) -> Result<()> {
    stream.set_nodelay(true).context("设置 TCP_NODELAY 失败")?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .context("设置读超时失败")?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .context("设置写超时失败")?;

    let peer_ip = stream.peer_addr().ok().map(|addr| addr.ip());
    if let Some(ip) = peer_ip
        && limiter.blocked(ip)
    {
        let _ = send_error(
            &mut stream,
            ErrorCode::Unauthorized,
            "认证失败次数过多，请 60 秒后再试",
        );
        bail!("IP {ip} 认证失败次数过多，暂时拒绝");
    }

    // ---- 握手 ----
    let payload = read_message(&mut stream).context("读取 Hello 失败")?;
    let hello = decode_client(&payload).context("解析 Hello 失败")?;
    let ClientMsg::Hello {
        version,
        token: client_token,
    } = hello
    else {
        let _ = send_error(&mut stream, ErrorCode::Protocol, "握手消息必须是 Hello");
        bail!("客户端未发送 Hello");
    };

    if version != PROTOCOL_VERSION {
        let _ = send_error(
            &mut stream,
            ErrorCode::VersionMismatch,
            &format!("协议版本 {version}，主机要求 {PROTOCOL_VERSION}"),
        );
        bail!("协议版本不匹配: 客户端 {version}");
    }

    if config.require_auth && !constant_time_eq(client_token.as_bytes(), token.as_bytes()) {
        if let Some(ip) = peer_ip {
            limiter.record_failure(ip);
        }
        let _ = send_error(&mut stream, ErrorCode::Unauthorized, "配对令牌错误");
        bail!("认证失败");
    }
    if let Some(ip) = peer_ip {
        limiter.record_success(ip);
    }

    let session_id = u64::from_le_bytes(
        config::random_bytes(8)
            .try_into()
            .map_err(|_| anyhow::anyhow!("随机数长度错误"))?,
    );
    let welcome = ServerMsg::Welcome {
        version: PROTOCOL_VERSION,
        session_id,
        server_id,
        fps: config.pipeline.fps as u16,
        strips: config.pipeline.strips as u16,
        quality: config.pipeline.jpeg_quality,
    };
    write_message(&mut stream, &encode_server(&welcome)).context("发送 Welcome 失败")?;

    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .context("设置读超时失败")?;

    let stop = Arc::new(AtomicBool::new(false));
    let last_input_seq = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let writer = Arc::new(std::sync::Mutex::new(
        stream.try_clone().context("克隆 TCP 连接失败")?,
    ));
    let inject_enabled = config.inject;

    // ---- 读线程：Ping/Pong、输入注入、Bye ----
    {
        let writer = Arc::clone(&writer);
        let stop = Arc::clone(&stop);
        let last_input_seq = Arc::clone(&last_input_seq);
        thread::Builder::new()
            .name("opendesk-host-read".into())
            .spawn(move || {
                let mut reader = stream;
                let mut sink = crate::inject::open(inject_enabled);
                loop {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    match read_message(&mut reader) {
                        Ok(payload) => match decode_client(&payload) {
                            Ok(ClientMsg::Ping { seq }) => {
                                let pong = encode_server(&ServerMsg::Pong { seq });
                                if let Ok(mut writer) = writer.lock() {
                                    let _ = write_message(&mut *writer, &pong);
                                }
                            }
                            Ok(ClientMsg::Input { seq, event }) => {
                                sink.apply(&event);
                                last_input_seq.store(seq, Ordering::Relaxed);
                            }
                            Ok(ClientMsg::Bye { reason }) => {
                                println!("[host] 客户端主动断开: {reason}");
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                            Ok(ClientMsg::Hello { .. }) => {
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                            Err(err) => {
                                eprintln!("[host] 控制消息解析失败: {err:#}");
                                stop.store(true, Ordering::Relaxed);
                                break;
                            }
                        },
                        Err(err) => {
                            // 读超时用于周期性检查 stop，属正常
                            if let Some(io_err) = err.downcast_ref::<std::io::Error>()
                                && matches!(
                                    io_err.kind(),
                                    ErrorKind::WouldBlock | ErrorKind::TimedOut
                                )
                            {
                                continue;
                            }
                            stop.store(true, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                // 会话结束：释放所有按下的键与鼠标键，避免主机按键卡住
                sink.release_all();
            })
            .context("创建读线程失败")?;
    }

    // ---- 采集 / 编码线程 ----
    let source = capture::open(config.source, config.pipeline.max_width)?;
    let stats = Arc::new(HostStats::default());
    let (raw_tx, raw_rx) = bounded::<Frame>(1);
    let (enc_tx, enc_rx) = bounded::<EncodedFrame>(2);

    spawn_capture(
        source,
        raw_tx,
        raw_rx.clone(),
        Arc::clone(&stats),
        Arc::clone(&stop),
        config.pipeline.fps,
    );
    spawn_encode(
        raw_rx,
        enc_tx,
        enc_rx.clone(),
        Arc::clone(&stats),
        Arc::clone(&stop),
        config.pipeline,
    );

    // ---- 发送循环 ----
    let session_start = Instant::now();
    let mut sent_frames = 0u64;
    let mut last_stats = Instant::now();
    let mut stats_frames = 0u32;

    let mut writer_guard = writer
        .lock()
        .map_err(|err| anyhow::anyhow!("获取写锁失败: {err}"))?;
    while !stop.load(Ordering::Relaxed) {
        let encoded = match enc_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(frame) => frame,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        };
        match write_frame(
            &mut writer_guard,
            &encoded,
            session_start,
            last_input_seq.load(Ordering::Relaxed),
        ) {
            Ok(()) => {
                sent_frames += 1;
                stats_frames += 1;
            }
            Err(err) => {
                eprintln!("[host] 发送帧失败: {err:#}");
                stop.store(true, Ordering::Relaxed);
                break;
            }
        }

        if last_stats.elapsed() >= Duration::from_secs(1) {
            let stats_msg = ServerMsg::Stats {
                fps: stats_frames.min(u16::MAX as u32) as u16,
                encode_ms: stats.last_encode_ms() as u16,
                dropped: stats.dropped(),
            };
            if write_message(&mut *writer_guard, &encode_server(&stats_msg)).is_err() {
                break;
            }
            stats_frames = 0;
            last_stats = Instant::now();
        }
    }

    stop.store(true, Ordering::Relaxed);
    drop(writer_guard);
    let _ = writer.lock().map(|mut w| w.flush());
    println!(
        "[host] 会话结束：发送 {sent_frames} 帧，丢弃 {} 帧",
        stats.dropped()
    );
    Ok(())
}

fn send_error(stream: &mut TcpStream, code: ErrorCode, message: &str) -> Result<()> {
    let msg = ServerMsg::Error {
        code,
        message: message.to_string(),
    };
    write_message(stream, &encode_server(&msg))
}

fn write_frame(
    writer: &mut TcpStream,
    frame: &EncodedFrame,
    session_start: Instant,
    last_input_seq: u32,
) -> Result<()> {
    let begin = ServerMsg::FrameBegin {
        frame_id: frame.id,
        width: frame.width,
        height: frame.height,
        strips: frame.strips.len() as u16,
        capture_ts_ms: session_start.elapsed().as_millis() as u64,
        encode_ms: frame.encode_ms as u16,
        last_input_seq,
    };
    write_message(writer, &encode_server(&begin))?;
    for (index, strip) in frame.strips.iter().enumerate() {
        let msg = ServerMsg::Strip {
            frame_id: frame.id,
            index: index as u16,
            y: strip.y,
            height: strip.height,
            data: strip.data.clone(),
        };
        write_message(writer, &encode_server(&msg))?;
    }
    write_message(
        writer,
        &encode_server(&ServerMsg::FrameEnd { frame_id: frame.id }),
    )
}

#[derive(Default)]
struct HostStats {
    captured: AtomicU64,
    encoded: AtomicU64,
    dropped: AtomicU64,
    last_encode_ms: AtomicU64,
}

impl HostStats {
    fn dropped(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed) as u32
    }
    fn last_encode_ms(&self) -> u64 {
        self.last_encode_ms.load(Ordering::Relaxed)
    }
}

fn spawn_capture(
    mut source: Box<dyn FrameSource>,
    tx: Sender<Frame>,
    rx: Receiver<Frame>,
    stats: Arc<HostStats>,
    stop: Arc<AtomicBool>,
    fps: f32,
) {
    let interval = Duration::from_secs_f32(1.0 / fps.max(1.0));
    thread::Builder::new()
        .name("opendesk-host-capture".into())
        .spawn(move || {
            let mut deadline = Instant::now();
            while !stop.load(Ordering::Relaxed) {
                match source.next_frame() {
                    Ok(frame) => {
                        stats.captured.fetch_add(1, Ordering::Relaxed);
                        if push_latest(&tx, &rx, frame) {
                            stats.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(err) => {
                        eprintln!("[host] 采集失败，停止会话: {err:#}");
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                }
                deadline += interval;
                let now = Instant::now();
                if deadline > now {
                    thread::sleep(deadline - now);
                } else {
                    deadline = now;
                }
            }
        })
        .expect("无法创建采集线程");
}

fn spawn_encode(
    raw_rx: Receiver<Frame>,
    tx: Sender<EncodedFrame>,
    rx: Receiver<EncodedFrame>,
    stats: Arc<HostStats>,
    stop: Arc<AtomicBool>,
    config: PipelineConfig,
) {
    thread::Builder::new()
        .name("opendesk-host-encode".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok(frame) = raw_rx.recv_timeout(Duration::from_millis(500)) else {
                    continue;
                };
                match encode::encode(frame, config.max_width, config.jpeg_quality, config.strips) {
                    Ok(encoded) => {
                        stats.encoded.fetch_add(1, Ordering::Relaxed);
                        stats
                            .last_encode_ms
                            .store(encoded.encode_ms as u64, Ordering::Relaxed);
                        if push_latest(&tx, &rx, encoded) {
                            stats.dropped.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(err) => eprintln!("[host] 编码失败: {err:#}"),
                }
            }
        })
        .expect("无法创建编码线程");
}

/// 有界通道投递最新值：满时丢弃最旧的，返回是否发生丢弃。
fn push_latest<T>(tx: &Sender<T>, rx: &Receiver<T>, mut value: T) -> bool {
    let mut dropped = false;
    loop {
        match tx.try_send(value) {
            Ok(()) => return dropped,
            Err(TrySendError::Full(returned)) => {
                let _ = rx.try_recv();
                dropped = true;
                value = returned;
            }
            Err(TrySendError::Disconnected(_)) => return dropped,
        }
    }
}
