//! 主机会话：QUIC/TLS 监听、认证、帧发送与输入注入。
//!
//! 线程/任务结构：
//! - tokio 主任务：accept 与每连接的写任务（帧、Stats、Pong）；
//! - tokio 读任务：Ping/Input/Bye，输入经 enigo 注入；
//! - 采集线程与编码线程：标准线程，输出经 tokio mpsc 交给写任务。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use tokio::sync::Notify;
use tracing::{info, warn};

use crate::capture::{self, Frame, FrameSource, SourceKind};
use crate::config::{self, Store, constant_time_eq, hex_encode};
use crate::encode::{self, EncodedFrame};
use crate::inject;
use crate::pipeline::PipelineConfig;
use crate::protocol::{
    self, ClientMsg, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_client, encode_server,
};
use crate::transport;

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
    attempts: Arc<std::sync::Mutex<HashMap<IpAddr, (u32, Instant)>>>,
}

impl AuthLimiter {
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
    transport::install_crypto_provider();

    let store = Store::default_store()?;
    let token = if config.require_auth {
        match &config.token {
            Some(token) => token.clone(),
            None => store.token()?,
        }
    } else {
        String::new()
    };
    let cert = transport::load_or_create_cert(store.dir())?;

    println!(
        "opendesk host 监听 {}:{}（QUIC + TLS 1.3）",
        config.bind, config.port
    );
    println!("证书指纹: {}", hex_encode(&cert.fingerprint));
    if config.require_auth {
        match config.token {
            Some(_) => println!("认证: 使用 --token 指定的令牌"),
            None => println!("配对令牌: {token}"),
        }
    } else {
        println!("认证: 已关闭（仅限回环地址）");
    }
    println!("等待客户端连接（Ctrl+C 退出）…");

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("创建 tokio 运行时失败")?;
    runtime.block_on(async move {
        let addr: SocketAddr = format!("{}:{}", config.bind, config.port)
            .parse()
            .with_context(|| format!("监听地址 {}:{} 非法", config.bind, config.port))?;
        let endpoint = Endpoint::server(transport::server_config(&cert)?, addr)
            .with_context(|| format!("无法在 {addr} 启动 QUIC 监听"))?;
        accept_loop(endpoint, config, token, AuthLimiter::default()).await
    })
}

/// QUIC 接受循环（供 `run` 与测试复用）。
pub async fn accept_loop(
    endpoint: Endpoint,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
) -> Result<()> {
    let active = Arc::new(AtomicBool::new(false));
    loop {
        let Some(incoming) = endpoint.accept().await else {
            break;
        };
        let conn = match incoming.await {
            Ok(conn) => conn,
            Err(err) => {
                eprintln!("[host] QUIC 握手失败: {err}");
                continue;
            }
        };
        let peer = conn.remote_address();
        info!(peer = %peer, "客户端连接");
        let config = config.clone();
        let token = token.clone();
        let limiter = limiter.clone();
        let active = Arc::clone(&active);
        tokio::spawn(async move {
            match serve_connection(conn, config, token, limiter, active).await {
                Ok(()) => info!(peer = %peer, "会话结束"),
                Err(err) => warn!(peer = %peer, error = %err, "会话异常结束"),
            }
        });
    }
    Ok(())
}

/// 活动会话标记：Drop 时释放，保证异常路径也能复位。
struct ActiveSession(Arc<AtomicBool>);

impl Drop for ActiveSession {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn serve_connection(
    conn: Connection,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
    active: Arc<AtomicBool>,
) -> Result<()> {
    let peer_ip = conn.remote_address().ip();
    let (mut send, mut recv) = conn.accept_bi().await.context("等待客户端双向流失败")?;

    // ---- 握手 ----
    let payload = transport::read_message(&mut recv)
        .await
        .context("读取 Hello 失败")?;
    let hello = decode_client(&payload).context("解析 Hello 失败")?;
    let ClientMsg::Hello {
        version,
        token: client_token,
    } = hello
    else {
        let _ = send_error(&mut send, ErrorCode::Protocol, "握手消息必须是 Hello").await;
        bail!("客户端未发送 Hello");
    };

    if version != PROTOCOL_VERSION {
        reject(
            &conn,
            &mut send,
            ErrorCode::VersionMismatch,
            &format!("协议版本 {version}，主机要求 {PROTOCOL_VERSION}"),
        )
        .await;
        bail!("协议版本不匹配: 客户端 {version}");
    }

    if limiter.blocked(peer_ip) {
        warn!(peer = %peer_ip, "认证失败次数过多，暂时拒绝");
        reject(
            &conn,
            &mut send,
            ErrorCode::Unauthorized,
            "认证失败次数过多，请 60 秒后再试",
        )
        .await;
        bail!("IP {peer_ip} 认证失败次数过多，暂时拒绝");
    }

    if config.require_auth && !constant_time_eq(client_token.as_bytes(), token.as_bytes()) {
        limiter.record_failure(peer_ip);
        warn!(peer = %peer_ip, "认证失败：配对令牌错误");
        reject(&conn, &mut send, ErrorCode::Unauthorized, "配对令牌错误").await;
        bail!("认证失败");
    }
    limiter.record_success(peer_ip);

    // ---- 单会话限制（AC-14）：已认证但主机忙时返回 Busy ----
    let _session = match active.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => ActiveSession(Arc::clone(&active)),
        Err(_) => {
            warn!(peer = %peer_ip, "已有活动会话，拒绝新连接");
            reject(&conn, &mut send, ErrorCode::Busy, "主机已有活动会话").await;
            bail!("主机已有活动会话");
        }
    };

    let session_id = u64::from_le_bytes(
        config::random_bytes(8)
            .try_into()
            .map_err(|_| anyhow::anyhow!("随机数长度错误"))?,
    );
    let welcome = ServerMsg::Welcome {
        version: PROTOCOL_VERSION,
        session_id,
        fps: config.pipeline.fps as u16,
        strips: config.pipeline.strips as u16,
        quality: config.pipeline.jpeg_quality,
    };
    transport::write_message(&mut send, &encode_server(&welcome))
        .await
        .context("发送 Welcome 失败")?;
    info!(session_id, peer = %peer_ip, "会话开始：认证通过");

    // ---- 采集 / 编码 ----
    let stop = Arc::new(AtomicBool::new(false));
    let stop_notify = Arc::new(Notify::new());
    let last_input = Arc::new(AtomicU32::new(0));
    let stats = Arc::new(HostStats::default());
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<EncodedFrame>(2);
    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);

    let source = capture::open(config.source, config.pipeline.max_width)?;
    spawn_encode_pipeline(
        source,
        frame_tx,
        Arc::clone(&stats),
        Arc::clone(&stop),
        config.pipeline,
    );

    let reader = tokio::spawn({
        let stop = Arc::clone(&stop);
        let stop_notify = Arc::clone(&stop_notify);
        let last_input = Arc::clone(&last_input);
        let inject_enabled = config.inject;
        async move {
            read_control(recv, inject_enabled, last_input, ctrl_tx, stop, stop_notify).await;
        }
    });

    // ---- 写任务：帧 + 控制消息 + 每秒 Stats ----
    let mut sent_frames = 0u64;
    let mut stats_frames = 0u32;
    let mut stats_tick = tokio::time::interval(Duration::from_secs(1));
    let close_reason: &str;

    loop {
        if stop.load(Ordering::Relaxed) {
            close_reason = "客户端断开";
            break;
        }
        tokio::select! {
            biased;
            _ = stop_notify.notified() => {
                close_reason = "客户端断开";
                break;
            }
            Some(payload) = ctrl_rx.recv() => {
                transport::write_message(&mut send, &payload).await.context("发送 Pong 失败")?;
            }
            Some(frame) = frame_rx.recv() => {
                write_frame(&mut send, &frame, last_input.load(Ordering::Relaxed))
                    .await
                    .context("发送帧失败")?;
                sent_frames += 1;
                stats_frames += 1;
            }
            _ = stats_tick.tick() => {
                let stats_msg = ServerMsg::Stats {
                    fps: stats_frames.min(u16::MAX as u32) as u16,
                    encode_ms: stats.last_encode_ms() as u16,
                    dropped: stats.dropped(),
                };
                transport::write_message(&mut send, &encode_server(&stats_msg))
                    .await
                    .context("发送 Stats 失败")?;
                stats_frames = 0;
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    reader.abort();
    let _ = send.finish();
    conn.close(0u32.into(), b"session ended");
    info!(
        session_id,
        reason = close_reason,
        frames = sent_frames,
        dropped = stats.dropped(),
        "会话结束"
    );
    Ok(())
}

async fn read_control(
    mut recv: RecvStream,
    inject_enabled: bool,
    last_input: Arc<AtomicU32>,
    ctrl_tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
) {
    let mut sink = inject::open(inject_enabled);
    loop {
        let payload = match transport::read_message(&mut recv).await {
            Ok(payload) => payload,
            Err(_) => break,
        };
        match decode_client(&payload) {
            Ok(ClientMsg::Ping { seq }) => {
                let pong = encode_server(&ServerMsg::Pong { seq });
                let _ = ctrl_tx.try_send(pong);
            }
            Ok(ClientMsg::Input { seq, event }) => {
                sink.apply(&event);
                last_input.store(seq, Ordering::Relaxed);
            }
            Ok(ClientMsg::Bye { reason }) => {
                println!("[host] 客户端主动断开: {reason}");
                break;
            }
            Ok(ClientMsg::Hello { .. }) => break,
            Err(err) => {
                eprintln!("[host] 控制消息解析失败: {err:#}");
                break;
            }
        }
    }
    // 会话结束：释放所有按下的键与鼠标键，避免主机按键卡住
    sink.release_all();
    stop.store(true, Ordering::Relaxed);
    stop_notify.notify_waiters();
}

/// 发送错误后等待片刻再关闭连接，确保对端能读到 `Error` 再看到连接关闭。
async fn reject(conn: &Connection, send: &mut SendStream, code: ErrorCode, message: &str) {
    let _ = send_error(send, code, message).await;
    let _ = send.finish();
    tokio::time::sleep(Duration::from_millis(200)).await;
    conn.close(1u32.into(), b"rejected");
}

async fn send_error(send: &mut SendStream, code: ErrorCode, message: &str) -> Result<()> {
    let msg = ServerMsg::Error {
        code,
        message: message.to_string(),
    };
    transport::write_message(send, &encode_server(&msg)).await
}

async fn write_frame(
    send: &mut SendStream,
    frame: &EncodedFrame,
    last_input_seq: u32,
) -> Result<()> {
    let begin = ServerMsg::FrameBegin {
        frame_id: frame.id,
        width: frame.width,
        height: frame.height,
        strips: frame.strips.len() as u16,
        capture_ts_ms: 0,
        encode_ms: frame.encode_ms as u16,
        last_input_seq,
    };
    transport::write_message(send, &encode_server(&begin)).await?;
    for (index, strip) in frame.strips.iter().enumerate() {
        let msg = ServerMsg::Strip {
            frame_id: frame.id,
            index: index as u16,
            y: strip.y,
            height: strip.height,
            data: strip.data.clone(),
        };
        transport::write_message(send, &encode_server(&msg)).await?;
    }
    transport::write_message(
        send,
        &encode_server(&ServerMsg::FrameEnd { frame_id: frame.id }),
    )
    .await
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

/// 采集线程 + 编码线程，最终把 `EncodedFrame` 送入 tokio 通道。
fn spawn_encode_pipeline(
    source: Box<dyn FrameSource>,
    frame_tx: tokio::sync::mpsc::Sender<EncodedFrame>,
    stats: Arc<HostStats>,
    stop: Arc<AtomicBool>,
    config: PipelineConfig,
) {
    let (raw_tx, raw_rx) = bounded::<Frame>(1);
    let raw_rx_for_drop = raw_rx.clone();

    // 采集线程
    {
        let stats = Arc::clone(&stats);
        let stop = Arc::clone(&stop);
        let interval = Duration::from_secs_f32(1.0 / config.fps.max(1.0));
        let mut source = source;
        std::thread::Builder::new()
            .name("opendesk-host-capture".into())
            .spawn(move || {
                let mut deadline = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    match source.next_frame() {
                        Ok(frame) => {
                            stats.captured.fetch_add(1, Ordering::Relaxed);
                            if push_latest(&raw_tx, &raw_rx_for_drop, frame) {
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
                        std::thread::sleep(deadline - now);
                    } else {
                        deadline = now;
                    }
                }
            })
            .expect("无法创建采集线程");
    }

    // 编码线程
    {
        let stop = Arc::clone(&stop);
        std::thread::Builder::new()
            .name("opendesk-host-encode".into())
            .spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let Ok(frame) = raw_rx.recv_timeout(Duration::from_millis(500)) else {
                        continue;
                    };
                    match encode::encode(
                        frame,
                        config.max_width,
                        config.jpeg_quality,
                        config.strips,
                    ) {
                        Ok(encoded) => {
                            stats.encoded.fetch_add(1, Ordering::Relaxed);
                            stats
                                .last_encode_ms
                                .store(encoded.encode_ms as u64, Ordering::Relaxed);
                            match frame_tx.try_send(encoded) {
                                Ok(()) => {}
                                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                            }
                        }
                        Err(err) => eprintln!("[host] 编码失败: {err:#}"),
                    }
                }
            })
            .expect("无法创建编码线程");
    }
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
