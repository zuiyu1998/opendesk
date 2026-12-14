//! 主机会话：QUIC/TLS 监听、认证、帧/音频发送与输入注入。
//!
//! 线程/任务结构：
//! - tokio 主任务：accept 与每连接的写任务（帧、音频、Stats、Pong）；
//! - tokio 读任务：Ping/Input/Bye，输入经 enigo 注入；
//! - 采集/编码线程与音频采集线程：标准线程，输出经 tokio mpsc 交给写任务。
//!
//! 0.0.1 起提供 [`start`]，由 GUI 启动/停止主机；[`run`] 保持 CLI 的阻塞语义。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use quinn::{Connection, Endpoint};
use rustls::pki_types::ServerName;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tracing::{info, warn};

use crate::audio;
use crate::capture::{self, Frame, FrameSource, SourceKind};
use crate::config::{self, Store, constant_time_eq, hex_encode, valid_instance_id};
use crate::encode::{self, EncodedFrame};
use crate::ids;
use crate::inject;
use crate::pipeline::PipelineConfig;
use crate::protocol::{
    self, ClientMsg, ErrorCode, PROTOCOL_VERSION, ServerMsg, decode_client, encode_server,
};
use crate::relay;
use crate::session::{self, Duplex};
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
    /// 是否采集并发送系统声音（启动时的初始值；运行时可用 `HostHandle` 开关）
    pub audio: bool,
    /// 运行时音频开关（GUI 使用）；`None` 时按 `audio` 初始值创建
    pub audio_enabled: Option<Arc<AtomicBool>>,
    /// 音频 Opus 码率（kbps）
    pub audio_bitrate_kbps: u32,
    /// 覆盖本机连接 ID；为 `None` 时使用持久化的 `id` 文件
    pub id: Option<String>,
    /// ID 服务地址；为 `None` 时不注册
    pub id_server: Option<String>,
    /// 中继服务地址；为 `None` 时不启用中继反向隧道
    pub relay: Option<String>,
    /// 中继 TCP/TLS 地址（UDP 被封时回退）
    pub relay_tcp: Option<String>,
    /// 会话事件（GUI 使用；CLI 为 `None`，状态打印到控制台）
    pub events: Option<Sender<HostEvent>>,
    /// 停止信号（GUI 使用；`None` 表示只能 Ctrl+C 结束）
    pub stop: Option<Arc<AtomicBool>>,
    /// 远程 Ctrl+Alt+End → 服务 SendSAS 的回调通道（agent 服务模式使用）
    pub sas_tx: Option<tokio::sync::mpsc::UnboundedSender<()>>,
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
            audio: true,
            audio_enabled: None,
            audio_bitrate_kbps: 48,
            id: None,
            id_server: None,
            relay: None,
            relay_tcp: None,
            events: None,
            stop: None,
            sas_tx: None,
        }
    }
}

/// 主机启动后对外可见的信息（GUI 与 CLI 共用）。
#[derive(Debug, Clone)]
pub struct HostInfo {
    pub bind: String,
    pub port: u16,
    pub token: String,
    pub fingerprint: [u8; 32],
    /// 使用 ID 服务时为已注册的 ID
    pub id: Option<String>,
    pub audio: bool,
}

/// 主机事件（GUI 用来更新状态面板）。
#[derive(Debug, Clone)]
pub enum HostEvent {
    ClientConnected { peer: String },
    ClientDisconnected { peer: String },
    IdRegistered { id: String, server: String },
    IdFailed { message: String },
    AudioError { message: String },
}

/// 已启动的主机：停止信号 + 后台线程。
pub struct HostHandle {
    pub info: HostInfo,
    stop: Arc<AtomicBool>,
    join: std::thread::JoinHandle<Result<()>>,
    /// 运行时音频开关（与当前/后续会话共享）
    audio_enabled: Arc<AtomicBool>,
    /// 启动时是否启用了音频；为 false 时没有采集线程，无法在运行时开启
    audio_available: bool,
}

impl HostHandle {
    /// 请求停止服务（监听与活动会话在数百毫秒内结束）。
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// 当前运行时音频是否开启。
    pub fn audio_enabled(&self) -> bool {
        self.audio_enabled.load(Ordering::Relaxed)
    }

    /// 运行时开关音频（仅影响当前/后续会话；需要启动时启用了音频）。
    pub fn set_audio_enabled(&self, enabled: bool) {
        self.audio_enabled.store(enabled, Ordering::Relaxed);
    }

    /// 启动时是否创建了音频采集链路（`HostConfig.audio`）。
    pub fn audio_available(&self) -> bool {
        self.audio_available
    }

    /// 等待主机线程结束（不主动停止；需要停止时先调用 [`HostHandle::stop`]）。
    pub fn join(self) -> Result<()> {
        match self.join.join() {
            Ok(result) => result,
            Err(_) => bail!("主机线程 panic"),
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

/// 启动主机并立即返回：GUI 用 [`HostHandle::stop`] 停止，CLI 用 [`run`] 阻塞。
pub fn start(config: HostConfig) -> Result<HostHandle> {
    start_with_store(Store::default_store()?, config)
}

/// 使用指定数据目录启动主机（测试/嵌入式使用）。
pub fn start_with_store(store: Store, mut config: HostConfig) -> Result<HostHandle> {
    transport::install_crypto_provider();

    let token = if config.require_auth {
        match &config.token {
            Some(token) => token.clone(),
            None => store.token()?,
        }
    } else {
        String::new()
    };
    let cert = transport::load_or_create_cert(store.dir())?;

    // ID：只有显式配置了 ID 服务才注册；ID 由调用方或持久化文件决定
    let id = match &config.id_server {
        Some(_) => Some(match &config.id {
            Some(id) => id.clone(),
            None => store.instance_id()?,
        }),
        None => None,
    };
    if let Some(id) = &id
        && !valid_instance_id(id)
    {
        bail!("连接 ID 必须是 6–12 位数字，收到 {id}");
    }

    // 运行时音频开关：GUI 可传入共享 AtomicBool，CLI/测试则由初始值创建。
    let audio_available = config.audio;
    let audio_enabled = config
        .audio_enabled
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(config.audio)));
    config.audio_enabled = Some(Arc::clone(&audio_enabled));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("创建 tokio 运行时失败")?;
    let endpoint = {
        let _enter = runtime.enter();
        let addr: SocketAddr = config::socket_addr(&config.bind, config.port)?;
        Endpoint::server(transport::server_config(&cert)?, addr)
            .with_context(|| format!("无法在 {addr} 启动 QUIC 监听"))?
    };
    let local_addr = endpoint.local_addr().context("读取主机监听地址失败")?;

    let stop = config
        .stop
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));

    println!(
        "opendesk host 监听 {}:{}（QUIC + TLS 1.3）",
        config.bind,
        local_addr.port()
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
    if let Some(id) = &id {
        println!(
            "连接 ID: {id}（ID 服务 {}）",
            config.id_server.as_deref().unwrap_or("-")
        );
    }
    if config.audio {
        println!(
            "音频: 已开启（系统声音 → Opus {} kbps）",
            config.audio_bitrate_kbps
        );
    } else {
        println!("音频: 已关闭");
    }
    println!("等待客户端连接（Ctrl+C 退出）…");

    // ID 注册线程
    if let (Some(server), Some(id)) = (config.id_server.clone(), id.clone()) {
        let secret = store.instance_secret()?;
        let notify: Option<Box<dyn Fn(ids::RegisterStatus) + Send>> = match config.events.clone() {
            Some(tx) => {
                let server_for_event = server.clone();
                let id_for_event = id.clone();
                let callback: Box<dyn Fn(ids::RegisterStatus) + Send> =
                    Box::new(move |status: ids::RegisterStatus| {
                        let event = match status {
                            ids::RegisterStatus::Registered => HostEvent::IdRegistered {
                                id: id_for_event.clone(),
                                server: server_for_event.clone(),
                            },
                            ids::RegisterStatus::Failed(message) => HostEvent::IdFailed { message },
                        };
                        let _ = tx.try_send(event);
                    });
                Some(callback)
            }
            None => None,
        };
        ids::spawn_registrar(
            server,
            id,
            secret,
            local_addr.port(),
            Arc::clone(&stop),
            notify,
        );
    }

    let accept_token = token.clone();
    let info = HostInfo {
        bind: config.bind.clone(),
        port: local_addr.port(),
        token,
        fingerprint: cert.fingerprint,
        id: id.clone(),
        audio: config.audio,
    };

    let relay_secret = if config.relay.is_some() {
        Some(store.instance_secret()?)
    } else {
        None
    };
    let id_secret = if config.id_server.is_some() {
        Some(store.instance_secret()?)
    } else {
        None
    };
    let accept_cert = cert.clone();
    let join = std::thread::Builder::new()
        .name("opendesk-host".into())
        .spawn(move || {
            let result = runtime.block_on(accept_loop_with(
                endpoint,
                config,
                accept_token,
                AuthLimiter::default(),
                relay_secret,
                id_secret,
                Some(accept_cert),
            ));
            if let Err(err) = &result {
                eprintln!("[host] 服务结束: {err:#}");
            }
            result
        })
        .context("无法创建主机线程")?;

    Ok(HostHandle {
        info,
        stop,
        join,
        audio_enabled,
        audio_available,
    })
}

/// 启动主机服务（阻塞，Ctrl+C 退出）。CLI 使用。
pub fn run(config: HostConfig) -> Result<()> {
    let handle = start(config)?;
    handle.join()
}

/// QUIC 接受循环（供 `start` 与测试复用）。
pub async fn accept_loop(
    endpoint: Endpoint,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
) -> Result<()> {
    accept_loop_with(endpoint, config, token, limiter, None, None, None).await
}

async fn accept_loop_with(
    endpoint: Endpoint,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
    relay_secret: Option<String>,
    id_secret: Option<String>,
    cert: Option<crate::transport::CertMaterial>,
) -> Result<()> {
    let active = Arc::new(AtomicBool::new(false));
    let stop = config.stop.clone();

    // ID 持久控制连接：从媒体端点连 ID 服务，观察地址即媒体公网映射；接收打洞通知。
    if let (Some(id), Some(id_server), Some(secret)) =
        (config.id.clone(), config.id_server.clone(), id_secret)
    {
        let control_endpoint = endpoint.clone();
        let control_stop = stop
            .clone()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let port = endpoint.local_addr().map(|addr| addr.port()).unwrap_or(0);
        tokio::spawn(async move {
            id_control(control_endpoint, id, id_server, secret, port, control_stop).await;
        });
    }

    // 中继反向隧道：主机主动连中继，无需公网入站端口
    if let (Some(relay_addr), Some(id), Some(id_server), Some(secret), Some(cert)) = (
        config.relay.clone(),
        config.id.clone(),
        config.id_server.clone(),
        relay_secret,
        cert,
    ) {
        let relay_stop = stop
            .clone()
            .unwrap_or_else(|| Arc::new(AtomicBool::new(false)));
        let relay_tcp = config.relay_tcp.clone();
        let config_for_relay = config.clone();
        let token_for_relay = token.clone();
        let limiter_for_relay = limiter.clone();
        let active_for_relay = Arc::clone(&active);
        tokio::spawn(async move {
            relay_presence(
                relay_addr,
                relay_tcp,
                id,
                id_server,
                secret,
                cert,
                config_for_relay,
                token_for_relay,
                limiter_for_relay,
                active_for_relay,
                relay_stop,
            )
            .await;
        });
    }

    // GUI 停止：关闭 endpoint，让 accept() 返回 None 退出循环
    if let Some(stop) = stop.clone() {
        let endpoint_for_stop = endpoint.clone();
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            endpoint_for_stop.close(0u32.into(), b"host stopped");
        });
    }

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

async fn id_control(
    endpoint: Endpoint,
    id: String,
    server: String,
    secret: String,
    port: u16,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        match ids::open_control(&endpoint, &server, &id, &secret, port).await {
            Ok(mut link) => {
                info!(
                    public = %link.public_addr,
                    server = %server,
                    "ID 控制连接已建立（可接收打洞通知）"
                );
                // 不在 select! 里取消读消息，避免丢掉半条长度前缀消息；
                // 租约由 registrar 续约，控制连接只负责接收打洞通知。
                while let Ok(addr) = ids::read_punch(&mut link).await {
                    punch_probe(&endpoint, addr).await;
                }
            }
            Err(err) => {
                warn!(server = %server, error = %err, "ID 控制连接失败，2 秒后重试");
            }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// 向客户端观察地址发一次 QUIC 探测，只为打开本端 NAT；客户端不会接受该 ALPN。
async fn punch_probe(endpoint: &Endpoint, addr: SocketAddr) {
    let Ok((config, _)) = transport::client_config_with_alpn(transport::PUNCH_ALPN) else {
        return;
    };
    if let Ok(connecting) = endpoint.connect_with(config, addr, transport::SERVER_NAME) {
        let _ = tokio::time::timeout(Duration::from_millis(300), connecting).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_presence(
    relay_addr: String,
    relay_tcp: Option<String>,
    id: String,
    id_server: String,
    secret: String,
    cert: transport::CertMaterial,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
    active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) {
    while !stop.load(Ordering::Relaxed) {
        if let Err(err) = relay_once(
            &relay_addr,
            relay_tcp.as_deref(),
            &id,
            &id_server,
            &secret,
            &cert,
            &config,
            &token,
            &limiter,
            &active,
        )
        .await
        {
            warn!(relay = %relay_addr, error = %err, "中继会话失败，2 秒后重试");
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_once(
    relay_addr: &str,
    relay_tcp: Option<&str>,
    id: &str,
    id_server: &str,
    secret: &str,
    cert: &transport::CertMaterial,
    config: &HostConfig,
    token: &str,
    limiter: &AuthLimiter,
    active: &Arc<AtomicBool>,
) -> Result<()> {
    match relay_once_quic(
        relay_addr, id, id_server, secret, cert, config, token, limiter, active,
    )
    .await
    {
        Ok(()) => Ok(()),
        Err(quic_err) => {
            let Some(tcp_addr) = relay_tcp else {
                return Err(quic_err);
            };
            warn!(
                relay = %relay_addr,
                tcp = %tcp_addr,
                error = %quic_err,
                "中继 QUIC 失败，尝试 TCP/TLS 回退"
            );
            relay_once_tcp(
                tcp_addr, id, id_server, secret, cert, config, token, limiter, active,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn relay_once_quic(
    relay_addr: &str,
    id: &str,
    id_server: &str,
    secret: &str,
    cert: &transport::CertMaterial,
    config: &HostConfig,
    token: &str,
    limiter: &AuthLimiter,
    active: &Arc<AtomicBool>,
) -> Result<()> {
    let ticket = ids::host_ticket_async(id_server, id, secret)
        .await
        .context("申请中继票据失败")?;
    let endpoint = transport::client_endpoint()?;
    let (client_config, _) = transport::client_config_with_alpn(relay::ALPN)?;
    let addr: SocketAddr = relay_addr
        .parse()
        .with_context(|| format!("中继地址 {relay_addr} 非法"))?;
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect_with(client_config, addr, transport::SERVER_NAME)?,
    )
    .await
    .map_err(|_| anyhow::anyhow!("连接中继超时"))?
    .context("连接中继失败")?;

    let (mut send, mut recv) = conn.open_bi().await.context("打开中继流失败")?;
    transport::write_message(&mut send, &relay::encode_allocate_host(id, &ticket))
        .await
        .context("发送 AllocateHost 失败")?;
    let response = transport::read_message(&mut recv)
        .await
        .context("读取 Allocated 失败")?;
    let session_id = relay::decode_allocated(&response)?;
    ids::set_relay_session_async(id_server, id, secret, session_id)
        .await
        .context("上报中继会话失败")?;
    info!(session_id, relay = %relay_addr, "中继会话已分配，等待客户端");

    let paired = tokio::time::timeout(Duration::from_secs(130), transport::read_message(&mut recv))
        .await
        .map_err(|_| anyhow::anyhow!("等待中继客户端超时"))?
        .context("读取 Paired 失败")?;
    relay::decode_paired(&paired)?;

    let stream = tokio::io::join(recv, send);
    let acceptor =
        tokio_rustls::TlsAcceptor::from(Arc::new(transport::stream_server_config(cert)?));
    let tls = acceptor
        .accept(stream)
        .await
        .context("中继嵌套 TLS 握手失败")?;
    let io = session::SessionIo::from_server_tls(tls);
    let peer_ip = conn.remote_address().ip();
    let peer = format!("relay:{relay_addr}");
    let result = serve_session(
        io,
        None,
        config.clone(),
        token.to_string(),
        limiter.clone(),
        Arc::clone(active),
        peer_ip,
        peer,
        "relay",
    )
    .await;
    conn.close(0u32.into(), b"relay session ended");
    result
}

#[allow(clippy::too_many_arguments)]
async fn relay_once_tcp(
    tcp_addr: &str,
    id: &str,
    id_server: &str,
    secret: &str,
    cert: &transport::CertMaterial,
    config: &HostConfig,
    token: &str,
    limiter: &AuthLimiter,
    active: &Arc<AtomicBool>,
) -> Result<()> {
    let ticket = ids::host_ticket_async(id_server, id, secret)
        .await
        .context("申请中继票据失败")?;
    let addr: SocketAddr = tcp_addr
        .parse()
        .with_context(|| format!("中继 TCP 地址 {tcp_addr} 非法"))?;
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| anyhow::anyhow!("连接中继 TCP 超时"))?
        .context("连接中继 TCP 失败")?;
    let (tls_config, _) = transport::stream_client_config_with_alpn(relay::ALPN)?;
    let server_name = ServerName::try_from(transport::SERVER_NAME)
        .map_err(|_| anyhow::anyhow!("TLS 服务名非法"))?
        .to_owned();
    let tls = TlsConnector::from(Arc::new(tls_config))
        .connect(server_name, tcp)
        .await
        .context("中继 TCP TLS 握手失败")?;
    let mut stream: Duplex = Box::new(tls);

    transport::write_message(&mut stream, &relay::encode_allocate_host(id, &ticket))
        .await
        .context("发送 AllocateHost 失败")?;
    let response = transport::read_message(&mut stream)
        .await
        .context("读取 Allocated 失败")?;
    let session_id = relay::decode_allocated(&response)?;
    ids::set_relay_session_async(id_server, id, secret, session_id)
        .await
        .context("上报中继会话失败")?;
    info!(
        session_id,
        relay = %tcp_addr,
        "中继 TCP 会话已分配，等待客户端"
    );

    let paired = tokio::time::timeout(
        Duration::from_secs(130),
        transport::read_message(&mut stream),
    )
    .await
    .map_err(|_| anyhow::anyhow!("等待中继客户端超时"))?
    .context("读取 Paired 失败")?;
    relay::decode_paired(&paired)?;

    let acceptor = TlsAcceptor::from(Arc::new(transport::stream_server_config(cert)?));
    let tls = acceptor
        .accept(stream)
        .await
        .context("中继 TCP 嵌套 TLS 握手失败")?;
    let io = session::SessionIo::from_server_tls(tls);
    let peer = format!("relay-tcp:{tcp_addr}");
    serve_session(
        io,
        None,
        config.clone(),
        token.to_string(),
        limiter.clone(),
        Arc::clone(active),
        addr.ip(),
        peer,
        "relay-tcp",
    )
    .await
}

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
    let peer = conn.remote_address().to_string();
    let (send, recv) = conn.accept_bi().await.context("等待客户端双向流失败")?;
    let io = session::SessionIo::from_quic(send, recv);
    serve_session(
        io,
        Some(conn),
        config,
        token,
        limiter,
        active,
        peer_ip,
        peer,
        "direct",
    )
    .await
}

/// 统一会话处理：直连 QUIC 与中继嵌套 TLS 共用同一条 `Hello/Welcome/Frame/Audio/Input` 逻辑。
#[allow(clippy::too_many_arguments)]
async fn serve_session(
    io: session::SessionIo,
    conn: Option<Connection>,
    config: HostConfig,
    token: String,
    limiter: AuthLimiter,
    active: Arc<AtomicBool>,
    peer_ip: IpAddr,
    peer: String,
    path: &'static str,
) -> Result<()> {
    let session::SessionIo {
        mut reader,
        mut writer,
    } = io;
    let events = config.events.clone();

    // ---- 握手 ----
    let payload = transport::read_message(&mut reader)
        .await
        .context("读取 Hello 失败")?;
    let hello = decode_client(&payload).context("解析 Hello 失败")?;
    let ClientMsg::Hello {
        version,
        token: client_token,
    } = hello
    else {
        let _ = send_error(&mut writer, ErrorCode::Protocol, "握手消息必须是 Hello").await;
        let _ = writer.shutdown().await;
        bail!("客户端未发送 Hello");
    };

    if version != PROTOCOL_VERSION {
        reject(
            conn.as_ref(),
            &mut writer,
            ErrorCode::VersionMismatch,
            &format!("协议版本 {version}，主机要求 {PROTOCOL_VERSION}"),
        )
        .await;
        bail!("协议版本不匹配: 客户端 {version}");
    }

    if limiter.blocked(peer_ip) {
        warn!(peer = %peer_ip, "认证失败次数过多，暂时拒绝");
        reject(
            conn.as_ref(),
            &mut writer,
            ErrorCode::Unauthorized,
            "认证失败次数过多，请 60 秒后再试",
        )
        .await;
        bail!("IP {peer_ip} 认证失败次数过多，暂时拒绝");
    }

    if config.require_auth && !constant_time_eq(client_token.as_bytes(), token.as_bytes()) {
        limiter.record_failure(peer_ip);
        warn!(peer = %peer_ip, "认证失败：配对令牌错误");
        reject(
            conn.as_ref(),
            &mut writer,
            ErrorCode::Unauthorized,
            "配对令牌错误",
        )
        .await;
        bail!("认证失败");
    }
    limiter.record_success(peer_ip);

    // ---- 单会话限制（AC-14）：已认证但主机忙时返回 Busy ----
    let _session = match active.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => ActiveSession(Arc::clone(&active)),
        Err(_) => {
            warn!(peer = %peer_ip, "已有活动会话，拒绝新连接");
            reject(
                conn.as_ref(),
                &mut writer,
                ErrorCode::Busy,
                "主机已有活动会话",
            )
            .await;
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
    transport::write_message(&mut writer, &encode_server(&welcome))
        .await
        .context("发送 Welcome 失败")?;
    info!(session_id, peer = %peer_ip, path, "会话开始：认证通过");
    if let Some(tx) = &events {
        let _ = tx.try_send(HostEvent::ClientConnected { peer: peer.clone() });
    }

    // ---- 采集 / 编码 ----
    let stop = Arc::new(AtomicBool::new(false));
    let stop_notify = Arc::new(Notify::new());
    let last_input = Arc::new(AtomicU32::new(0));
    let stats = Arc::new(HostStats::default());
    let (frame_tx, mut frame_rx) = tokio::sync::mpsc::channel::<EncodedFrame>(2);
    let (ctrl_tx, mut ctrl_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let (audio_tx, mut audio_rx) = tokio::sync::mpsc::channel::<(u32, Vec<u8>)>(8);

    let source = capture::open(config.source, config.pipeline.max_width)?;
    spawn_encode_pipeline(
        source,
        frame_tx,
        Arc::clone(&stats),
        Arc::clone(&stop),
        config.pipeline,
    );

    // 音频采集线程：失败只记录，不影响画面/输入
    let audio_enabled = config
        .audio_enabled
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(config.audio)));
    let audio_thread = if config.audio {
        match audio::spawn_capture(
            audio_tx,
            Arc::clone(&stop),
            config.audio_bitrate_kbps,
            Arc::clone(&audio_enabled),
        ) {
            Ok(handle) => Some(handle),
            Err(err) => {
                warn!(error = %err, "音频采集不可用");
                if let Some(tx) = &events {
                    let _ = tx.try_send(HostEvent::AudioError {
                        message: format!("{err:#}"),
                    });
                }
                None
            }
        }
    } else {
        None
    };

    let reader = tokio::spawn({
        let stop = Arc::clone(&stop);
        let stop_notify = Arc::clone(&stop_notify);
        let last_input = Arc::clone(&last_input);
        let inject_enabled = config.inject;
        let sas_tx = config.sas_tx.clone();
        async move {
            read_control(
                reader,
                inject_enabled,
                last_input,
                ctrl_tx,
                stop,
                stop_notify,
                sas_tx,
            )
            .await;
        }
    });

    // ---- 写任务：帧 + 音频 + 控制消息 + 每秒 Stats ----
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
                transport::write_message(&mut writer, &payload).await.context("发送 Pong 失败")?;
            }
            Some((seq, data)) = audio_rx.recv(), if config.audio => {
                let msg = ServerMsg::Audio { seq, data };
                transport::write_message(&mut writer, &encode_server(&msg))
                    .await
                    .context("发送音频失败")?;
            }
            Some(frame) = frame_rx.recv() => {
                write_frame(&mut writer, &frame, last_input.load(Ordering::Relaxed))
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
                transport::write_message(&mut writer, &encode_server(&stats_msg))
                    .await
                    .context("发送 Stats 失败")?;
                stats_frames = 0;
            }
        }
    }

    stop.store(true, Ordering::Relaxed);
    reader.abort();
    let _ = writer.shutdown().await;
    if let Some(conn) = conn {
        conn.close(0u32.into(), b"session ended");
    }
    if let Some(handle) = audio_thread {
        let _ = handle.join();
    }
    if let Some(tx) = &events {
        let _ = tx.try_send(HostEvent::ClientDisconnected { peer });
    }
    info!(
        session_id,
        reason = close_reason,
        frames = sent_frames,
        dropped = stats.dropped(),
        path,
        "会话结束"
    );
    Ok(())
}

fn is_sas_shortcut(key: &protocol::Key, pressed: bool, ctrl: bool, alt: bool) -> bool {
    matches!(key, protocol::Key::End) && pressed && ctrl && alt
}

async fn read_control<R: tokio::io::AsyncRead + Send + Unpin>(
    mut recv: R,
    inject_enabled: bool,
    last_input: Arc<AtomicU32>,
    ctrl_tx: tokio::sync::mpsc::Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    sas_tx: Option<tokio::sync::mpsc::UnboundedSender<()>>,
) {
    let mut sink = inject::open(inject_enabled);
    let mut ctrl_down = false;
    let mut alt_down = false;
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
                let mut consumed = false;
                match &event {
                    protocol::InputEvent::Key { key, pressed } => {
                        use protocol::Key;
                        match key {
                            Key::ControlLeft | Key::ControlRight => ctrl_down = *pressed,
                            Key::AltLeft | Key::AltRight => alt_down = *pressed,
                            // RDP 习惯：Ctrl+Alt+End 等价 Ctrl+Alt+Del；agent 模式下
                            // 转成服务 SendSAS，而不是注入本地 End。
                            Key::End if is_sas_shortcut(key, *pressed, ctrl_down, alt_down) => {
                                if let Some(tx) = &sas_tx {
                                    let _ = tx.send(());
                                    consumed = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    protocol::InputEvent::ReleaseAll => {
                        ctrl_down = false;
                        alt_down = false;
                    }
                    _ => {}
                }
                if !consumed {
                    sink.apply(&event);
                }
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
async fn reject<W: tokio::io::AsyncWrite + Unpin>(
    conn: Option<&Connection>,
    send: &mut W,
    code: ErrorCode,
    message: &str,
) {
    let _ = send_error(send, code, message).await;
    let _ = send.shutdown().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    if let Some(conn) = conn {
        conn.close(1u32.into(), b"rejected");
    }
}

async fn send_error<W: tokio::io::AsyncWrite + Unpin>(
    send: &mut W,
    code: ErrorCode,
    message: &str,
) -> Result<()> {
    let msg = ServerMsg::Error {
        code,
        message: message.to_string(),
    };
    transport::write_message(send, &encode_server(&msg)).await
}

async fn write_frame<W: tokio::io::AsyncWrite + Unpin>(
    send: &mut W,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_alt_end_maps_to_sas() {
        assert!(is_sas_shortcut(&protocol::Key::End, true, true, true));
        assert!(!is_sas_shortcut(&protocol::Key::End, false, true, true));
        assert!(!is_sas_shortcut(&protocol::Key::End, true, false, true));
        assert!(!is_sas_shortcut(&protocol::Key::End, true, true, false));
        assert!(!is_sas_shortcut(&protocol::Key::Delete, true, true, true));
    }
}
