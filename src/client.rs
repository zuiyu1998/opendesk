//! 客户端会话：QUIC/TLS 连接、证书指纹 TOFU、帧接收解码、输入上行与自动重连。

use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Context;
use crossbeam_channel::{Sender as EventSender, TrySendError};
use quinn::{Connection, Endpoint};
use rustls::pki_types::ServerName;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::Receiver as InputReceiver;
use tracing::{error, info, warn};

use crate::audio::{AudioDecoder, AudioPlayer};
use crate::config::{Store, hex_encode, valid_instance_id};
use crate::decode::{self, DecodedFrame};
use crate::encode::EncodedStrip;
use crate::ids;
use crate::protocol::{
    ClientMsg, ErrorCode, InputEvent, PROTOCOL_VERSION, ServerMsg, decode_server, encode_client,
};
use crate::relay;
use crate::session;
use crate::transport;

/// 客户端连接参数。
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// 主机地址（`ip:port`）或 6–12 位数字 ID
    pub addr: String,
    pub token: String,
    /// 忽略已固定的证书指纹并重新固定（`--reset-pin`）
    pub reset_pin: bool,
    /// 是否请求/播放主机音频（启动时的初始值；运行时可用共享开关静音）
    pub audio: bool,
    /// 运行时播放开关（GUI 使用）；`None` 时按 `audio` 初始值创建
    pub audio_enabled: Option<Arc<AtomicBool>>,
    /// 强制走中继路径（需要按 ID 连接；CLI `--relay`）
    pub relay: bool,
    /// 优先直连/打洞，失败自动走中继
    pub prefer_direct: bool,
    /// 直连/打洞总预算（毫秒）
    pub direct_timeout_ms: u64,
    /// 中继连接预算（毫秒）
    pub relay_timeout_ms: u64,
    /// 按 ID 连接时使用的 ID 服务地址
    pub id_server: String,
}

/// 客户端向 UI 上报的事件。
pub enum ClientEvent {
    Connecting {
        attempt: u32,
    },
    Connected {
        fingerprint: [u8; 32],
        session_id: u64,
        /// 实际路径：`direct` 或 `relay`
        path: &'static str,
    },
    Frame(Box<DecodedFrame>),
    Stats {
        fps: f32,
        mbps: f32,
        rtt_ms: f32,
        decode_ms: f32,
        input_p50_ms: f32,
        input_p95_ms: f32,
        input_samples: u32,
        /// 音频包速率（包/秒，20 ms 包对应约 50/s）
        audio_fps: f32,
    },
    Disconnected {
        reason: String,
        will_retry: bool,
    },
}

impl std::fmt::Debug for ClientEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Connecting { attempt } => write!(f, "Connecting(attempt={attempt})"),
            Self::Connected { .. } => f.write_str("Connected"),
            Self::Frame(frame) => write!(f, "Frame(id={})", frame.id),
            Self::Stats { .. } => f.write_str("Stats"),
            Self::Disconnected { reason, will_retry } => {
                write!(f, "Disconnected({reason}, retry={will_retry})")
            }
        }
    }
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
const MAX_PENDING_INPUTS: usize = 256;
const MAX_LATENCY_SAMPLES: usize = 120;

fn retry(message: impl Into<String>) -> ConnectError {
    ConnectError::Retry(message.into())
}

fn fatal(message: impl Into<String>) -> ConnectError {
    ConnectError::Fatal(message.into())
}

/// 启动客户端线程：自动重连最多 5 次，退避 1/2/4/8/10 s。
pub fn spawn(
    config: ClientConfig,
    events: EventSender<ClientEvent>,
    inputs: InputReceiver<InputEvent>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    match Store::default_store() {
        Ok(store) => spawn_with_store(config, store, events, inputs, stop),
        Err(err) => {
            let _ = events.send(ClientEvent::Disconnected {
                reason: format!("无法初始化配置目录: {err:#}"),
                will_retry: false,
            });
            thread::spawn(|| {})
        }
    }
}

/// 使用指定 Store 启动客户端线程（测试用，便于隔离 pins）。
pub fn spawn_with_store(
    config: ClientConfig,
    store: Store,
    events: EventSender<ClientEvent>,
    inputs: InputReceiver<InputEvent>,
    stop: Arc<AtomicBool>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("opendesk-client".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = events.send(ClientEvent::Disconnected {
                        reason: format!("创建 tokio 运行时失败: {err}"),
                        will_retry: false,
                    });
                    return;
                }
            };
            runtime.block_on(run_loop(config, store, events, inputs, stop));
        })
        .expect("无法创建客户端线程")
}

async fn run_loop(
    config: ClientConfig,
    store: Store,
    events: EventSender<ClientEvent>,
    mut inputs: InputReceiver<InputEvent>,
    stop: Arc<AtomicBool>,
) {
    transport::install_crypto_provider();

    let mut attempt = 0u32;
    let path_state = Arc::new(AtomicU8::new(0));
    loop {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        info!(attempt, "尝试连接");
        let _ = events.send(ClientEvent::Connecting { attempt });

        match connect_once(
            &config,
            &store,
            &events,
            &mut inputs,
            &stop,
            &path_state,
            path_state.load(Ordering::Relaxed) == 2,
        )
        .await
        {
            Ok(path) => {
                info!(path, "会话结束");
                let _ = events.send(ClientEvent::Disconnected {
                    reason: "已断开".into(),
                    will_retry: false,
                });
                return;
            }
            Err(ConnectError::Fatal(reason)) => {
                error!(error = %reason, "连接失败（致命）");
                let _ = events.send(ClientEvent::Disconnected {
                    reason,
                    will_retry: false,
                });
                return;
            }
            Err(ConnectError::Retry(reason)) => {
                let will_retry = attempt < MAX_ATTEMPTS && !stop.load(Ordering::Relaxed);
                warn!(error = %reason, will_retry, "连接中断");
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
                let deadline = Instant::now() + Duration::from_secs(delay);
                while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }
}

/// 连接策略：直连/打洞优先，失败自动中继；`prefer_relay` 用于重连时优先上次路径。
async fn connect_once(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    prefer_relay: bool,
) -> Result<&'static str, ConnectError> {
    let endpoint = transport::client_endpoint().map_err(|err| retry(format!("{err:#}")))?;

    if !valid_instance_id(&config.addr) {
        let addr = resolve(&config.addr)?;
        return connect_direct_address(
            config, store, events, inputs, stop, path_state, &endpoint, addr,
        )
        .await;
    }

    if config.id_server.is_empty() {
        return Err(fatal(
            "按 ID 连接需要 ID 服务地址（config.toml 的 [id].server 或 --id-server）",
        ));
    }

    if !config.relay
        && !prefer_relay
        && config.prefer_direct
        && let Ok(Some(path)) =
            try_direct_punch(config, store, events, inputs, stop, path_state, &endpoint).await
    {
        return Ok(path);
    }

    let relay_error = match connect_relay(config, store, events, inputs, stop, path_state).await {
        Ok(()) => return Ok("relay"),
        Err(err) => {
            if config.relay {
                return Err(err);
            }
            err
        }
    };

    if prefer_relay
        && let Ok(Some(path)) =
            try_direct_punch(config, store, events, inputs, stop, path_state, &endpoint).await
    {
        return Ok(path);
    }

    Err(relay_error)
}

/// 查询候选 + 请求打洞 + 在预算内尝试候选地址。
async fn try_direct_punch(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    endpoint: &Endpoint,
) -> Result<Option<&'static str>, ConnectError> {
    let info = ids::lookup_punch(endpoint, &config.id_server, &config.addr)
        .await
        .map_err(|err| retry(format!("直连候选查询失败: {err:#}")))?;
    let Some(info) = info else {
        return Ok(None);
    };
    if info.candidates.is_empty() {
        return Ok(None);
    }
    if let Err(err) = ids::request_punch(endpoint, &config.id_server, &config.addr).await {
        warn!(error = %err, "打洞请求失败，仍尝试候选地址");
    }
    let deadline = Instant::now() + Duration::from_millis(config.direct_timeout_ms.max(200));
    for candidate in &info.candidates {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok(addr) = candidate.parse::<SocketAddr>() else {
            continue;
        };
        match connect_direct_candidate(
            config, store, events, inputs, stop, path_state, endpoint, addr, remaining,
        )
        .await
        {
            Ok(path) => return Ok(Some(path)),
            Err(ConnectError::Fatal(reason)) => return Err(fatal(reason)),
            Err(ConnectError::Retry(reason)) => {
                warn!(candidate = %candidate, error = %reason, "直连候选失败");
            }
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
async fn connect_direct_candidate(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    endpoint: &Endpoint,
    addr: SocketAddr,
    timeout: Duration,
) -> Result<&'static str, ConnectError> {
    let (client_config, observed) =
        transport::client_config().map_err(|err| fatal(format!("TLS 配置失败: {err:#}")))?;
    let connecting = endpoint
        .connect_with(client_config, addr, transport::SERVER_NAME)
        .map_err(|err| retry(format!("发起直连失败: {err}")))?;
    let conn: Connection = tokio::time::timeout(timeout, connecting)
        .await
        .map_err(|_| retry("直连/打洞超时"))?
        .map_err(|err| retry(format!("直连握手失败: {err}")))?;
    let fingerprint = observed
        .lock()
        .map_err(|_| fatal("读取证书指纹失败"))?
        .ok_or_else(|| fatal("未获得服务端证书指纹"))?;
    verify_pin(
        store,
        &format!("id:{}", config.addr),
        fingerprint,
        config.reset_pin,
    )?;
    let (send, recv) = conn
        .open_bi()
        .await
        .map_err(|err| retry(format!("打开双向流失败: {err}")))?;
    let io = session::SessionIo::from_quic(send, recv);
    let result = run_session(
        io,
        config,
        events,
        inputs,
        stop,
        path_state,
        fingerprint,
        addr.to_string(),
        "direct",
    )
    .await;
    conn.close(0u32.into(), b"client done");
    result?;
    Ok("direct")
}

#[allow(clippy::too_many_arguments)]
async fn connect_direct_address(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    endpoint: &quinn::Endpoint,
    addr: SocketAddr,
) -> Result<&'static str, ConnectError> {
    let pin_key = config.addr.clone();
    let (client_config, observed) =
        transport::client_config().map_err(|err| fatal(format!("TLS 配置失败: {err:#}")))?;

    let connecting = endpoint
        .connect_with(client_config, addr, transport::SERVER_NAME)
        .map_err(|err| retry(format!("发起连接失败: {err}")))?;
    let conn: Connection = tokio::time::timeout(CONNECT_TIMEOUT, connecting)
        .await
        .map_err(|_| retry("QUIC 握手超时"))?
        .map_err(|err| retry(format!("QUIC 握手失败: {err}")))?;

    // ---- TOFU：证书指纹固定（在任何应用数据发出前校验）----
    let fingerprint = observed
        .lock()
        .map_err(|_| fatal("读取证书指纹失败"))?
        .ok_or_else(|| fatal("未获得服务端证书指纹"))?;
    verify_pin(store, &pin_key, fingerprint, config.reset_pin)?;

    let (send, recv) = conn
        .open_bi()
        .await
        .map_err(|err| retry(format!("打开双向流失败: {err}")))?;
    let io = session::SessionIo::from_quic(send, recv);
    let result = run_session(
        io,
        config,
        events,
        inputs,
        stop,
        path_state,
        fingerprint,
        addr.to_string(),
        "direct",
    )
    .await;
    conn.close(0u32.into(), b"client done");
    result?;
    Ok("direct")
}

/// 中继路径：按 ID 查询中继票据，连中继、配对、嵌套 TLS，再进入统一会话处理。
async fn connect_relay(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
) -> Result<(), ConnectError> {
    if !valid_instance_id(&config.addr) {
        return Err(fatal("中继连接需要按 ID 连接（6–12 位数字）"));
    }
    if config.id_server.is_empty() {
        return Err(fatal(
            "按 ID 中继连接需要 ID 服务地址（config.toml 的 [id].server 或 --id-server）",
        ));
    }
    let relay = ids::lookup_relay_async(&config.id_server, &config.addr)
        .await
        .map_err(|err| retry(format!("中继信息查询失败: {err:#}")))?
        .ok_or_else(|| {
            fatal(format!(
                "ID {} 未注册、主机不在线或未启用中继（ID 服务 {}）",
                config.addr, config.id_server
            ))
        })?;

    match connect_relay_quic(config, store, events, inputs, stop, path_state, &relay).await {
        Ok(()) => Ok(()),
        Err(quic_err) => {
            if relay.relay_tcp_addr.is_empty() {
                return Err(quic_err);
            }
            warn!(
                relay = %relay.relay_addr,
                tcp = %relay.relay_tcp_addr,
                error = %quic_err,
                "中继 QUIC 失败，尝试 TCP/TLS 回退"
            );
            connect_relay_tcp(config, store, events, inputs, stop, path_state, &relay).await
        }
    }
}

async fn connect_relay_quic(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    relay: &ids::RelayEndpoint,
) -> Result<(), ConnectError> {
    let pin_key = format!("id:{}", config.addr);

    let endpoint = transport::client_endpoint().map_err(|err| retry(format!("{err:#}")))?;
    let (relay_config, _) = transport::client_config_with_alpn(relay::ALPN)
        .map_err(|err| fatal(format!("中继 TLS 配置失败: {err:#}")))?;
    let addr: SocketAddr = relay
        .relay_addr
        .parse()
        .map_err(|_| fatal(format!("中继地址 {} 非法", relay.relay_addr)))?;
    let connecting = endpoint
        .connect_with(relay_config, addr, transport::SERVER_NAME)
        .map_err(|err| retry(format!("连接中继失败: {err}")))?;
    let conn: Connection = tokio::time::timeout(
        Duration::from_millis(config.relay_timeout_ms.max(500)),
        connecting,
    )
    .await
    .map_err(|_| retry("连接中继超时"))?
    .map_err(|err| retry(format!("中继 QUIC 握手失败: {err}")))?;

    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|err| retry(format!("打开中继流失败: {err}")))?;
    transport::write_message(
        &mut send,
        &relay::encode_connect_client(relay.session_id, &relay.ticket),
    )
    .await
    .map_err(|err| retry(format!("发送 ConnectClient 失败: {err:#}")))?;
    let response = transport::read_message(&mut recv)
        .await
        .map_err(|err| retry(format!("读取 Paired 失败: {err:#}")))?;
    relay::decode_paired(&response).map_err(|err| fatal(format!("中继拒绝连接: {err:#}")))?;

    // ---- 嵌套 TLS：中继只转发字节，主机身份仍由证书指纹 TOFU 保证 ----
    let stream = tokio::io::join(recv, send);
    let (tls_config, observed) = transport::stream_client_config()
        .map_err(|err| fatal(format!("嵌套 TLS 配置失败: {err:#}")))?;
    let server_name = ServerName::try_from(transport::SERVER_NAME)
        .map_err(|_| fatal("TLS 服务名非法"))?
        .to_owned();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(tls_config))
        .connect(server_name, stream)
        .await
        .map_err(|err| retry(format!("中继嵌套 TLS 握手失败: {err}")))?;
    let fingerprint = observed
        .lock()
        .map_err(|_| fatal("读取证书指纹失败"))?
        .ok_or_else(|| fatal("未获得主机证书指纹"))?;
    verify_pin(store, &pin_key, fingerprint, config.reset_pin)?;

    let io = session::SessionIo::from_client_tls(tls);
    let result = run_session(
        io,
        config,
        events,
        inputs,
        stop,
        path_state,
        fingerprint,
        relay.relay_addr.clone(),
        "relay",
    )
    .await;
    conn.close(0u32.into(), b"relay client done");
    drop(endpoint);
    result
}

/// TOFU 指纹校验/固定（直连与中继路径共用）。
fn verify_pin(
    store: &Store,
    pin_key: &str,
    fingerprint: [u8; 32],
    reset_pin: bool,
) -> Result<(), ConnectError> {
    match store.load_pin(pin_key) {
        Ok(Some(pin)) if pin == fingerprint => {}
        Ok(Some(pin)) if reset_pin => {
            store
                .store_pin(pin_key, fingerprint)
                .map_err(|err| fatal(format!("更新证书指纹失败: {err:#}")))?;
            println!(
                "[client] 已重置证书指纹: {} -> {}",
                hex_encode(&pin),
                hex_encode(&fingerprint)
            );
        }
        Ok(Some(pin)) => {
            return Err(fatal(format!(
                "证书指纹与已记录的不一致（{} != {}）。若确认是主机重装或重置，请使用 --reset-pin",
                hex_encode(&pin),
                hex_encode(&fingerprint)
            )));
        }
        Ok(None) => {
            store
                .store_pin(pin_key, fingerprint)
                .map_err(|err| fatal(format!("记录证书指纹失败: {err:#}")))?;
        }
        Err(err) => return Err(fatal(format!("读取证书指纹记录失败: {err:#}"))),
    }
    Ok(())
}

async fn connect_relay_tcp(
    config: &ClientConfig,
    store: &Store,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    relay: &ids::RelayEndpoint,
) -> Result<(), ConnectError> {
    let pin_key = format!("id:{}", config.addr);
    let addr: SocketAddr = relay
        .relay_tcp_addr
        .parse()
        .map_err(|_| fatal(format!("中继 TCP 地址 {} 非法", relay.relay_tcp_addr)))?;
    let tcp = tokio::time::timeout(
        Duration::from_millis(config.relay_timeout_ms.max(500)),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    .map_err(|_| retry("连接中继 TCP 超时"))?
    .map_err(|err| retry(format!("连接中继 TCP 失败: {err}")))?;
    let (outer_config, _) = transport::stream_client_config_with_alpn(relay::ALPN)
        .map_err(|err| fatal(format!("中继 TCP TLS 配置失败: {err:#}")))?;
    let server_name = ServerName::try_from(transport::SERVER_NAME)
        .map_err(|_| fatal("TLS 服务名非法"))?
        .to_owned();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(outer_config))
        .connect(server_name, tcp)
        .await
        .map_err(|err| retry(format!("中继 TCP TLS 握手失败: {err}")))?;
    let mut stream: session::Duplex = Box::new(tls);
    transport::write_message(
        &mut stream,
        &relay::encode_connect_client(relay.session_id, &relay.ticket),
    )
    .await
    .map_err(|err| retry(format!("发送 ConnectClient 失败: {err:#}")))?;
    let response = transport::read_message(&mut stream)
        .await
        .map_err(|err| retry(format!("读取 Paired 失败: {err:#}")))?;
    relay::decode_paired(&response).map_err(|err| fatal(format!("中继拒绝连接: {err:#}")))?;

    let (nested_config, observed) = transport::stream_client_config()
        .map_err(|err| fatal(format!("嵌套 TLS 配置失败: {err:#}")))?;
    let server_name = ServerName::try_from(transport::SERVER_NAME)
        .map_err(|_| fatal("TLS 服务名非法"))?
        .to_owned();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(nested_config))
        .connect(server_name, stream)
        .await
        .map_err(|err| retry(format!("中继 TCP 嵌套 TLS 握手失败: {err}")))?;
    let fingerprint = observed
        .lock()
        .map_err(|_| fatal("读取证书指纹失败"))?
        .ok_or_else(|| fatal("未获得主机证书指纹"))?;
    verify_pin(store, &pin_key, fingerprint, config.reset_pin)?;

    let io = session::SessionIo::from_client_tls(tls);
    run_session(
        io,
        config,
        events,
        inputs,
        stop,
        path_state,
        fingerprint,
        relay.relay_tcp_addr.clone(),
        "relay",
    )
    .await
}

/// 统一会话处理：直连 QUIC 与中继嵌套 TLS 共用。
#[allow(clippy::too_many_arguments)]
async fn run_session(
    io: session::SessionIo,
    config: &ClientConfig,
    events: &EventSender<ClientEvent>,
    inputs: &mut InputReceiver<InputEvent>,
    stop: &Arc<AtomicBool>,
    path_state: &Arc<AtomicU8>,
    fingerprint: [u8; 32],
    peer: String,
    path: &'static str,
) -> Result<(), ConnectError> {
    let session::SessionIo {
        mut reader,
        mut writer,
    } = io;

    // ---- 握手 ----
    let hello = ClientMsg::Hello {
        version: PROTOCOL_VERSION,
        token: config.token.clone(),
    };
    transport::write_message(&mut writer, &encode_client(&hello))
        .await
        .map_err(|err| retry(format!("发送 Hello 失败: {err:#}")))?;

    let payload = transport::read_message(&mut reader)
        .await
        .map_err(|err| retry(format!("读取 Welcome 失败: {err:#}")))?;
    let welcome =
        decode_server(&payload).map_err(|err| fatal(format!("解析 Welcome 失败: {err:#}")))?;

    let session_id = match welcome {
        ServerMsg::Welcome {
            version,
            session_id,
            ..
        } => {
            if version != PROTOCOL_VERSION {
                return Err(fatal(format!(
                    "协议版本不匹配：主机 {version}，客户端 {PROTOCOL_VERSION}"
                )));
            }
            session_id
        }
        ServerMsg::Error { code, message } => {
            let hint = match code {
                ErrorCode::Unauthorized => "（请检查 --token）",
                ErrorCode::VersionMismatch => "（请升级客户端或主机）",
                _ => "",
            };
            return Err(fatal(format!("主机拒绝连接: {message}{hint}")));
        }
        other => return Err(fatal(format!("握手阶段收到意外消息: {other:?}"))),
    };

    info!(
        session_id,
        fingerprint = %hex_encode(&fingerprint),
        peer = %peer,
        target = %config.addr,
        path,
        "会话已连接"
    );
    path_state.store(if path == "relay" { 2 } else { 1 }, Ordering::Relaxed);
    let _ = events.send(ClientEvent::Connected {
        fingerprint,
        session_id,
        path,
    });

    // ---- 音频：解码 Opus 并用 cpal 播放；设备不可用时只禁用音频 ----
    let audio_enabled = config
        .audio_enabled
        .clone()
        .unwrap_or_else(|| Arc::new(AtomicBool::new(config.audio)));
    let mut audio_decoder = if config.audio {
        match AudioDecoder::new() {
            Ok(decoder) => Some(decoder),
            Err(err) => {
                eprintln!("[client] 音频解码不可用: {err:#}");
                None
            }
        }
    } else {
        None
    };
    let mut audio_player = if audio_decoder.is_some() {
        match AudioPlayer::start() {
            Ok(player) => Some(player),
            Err(err) => {
                eprintln!("[client] 音频播放不可用（继续无音频串流）: {err:#}");
                audio_decoder = None;
                None
            }
        }
    } else {
        None
    };

    // ---- 读任务：只负责把完整消息交给主循环 ----
    let (msg_tx, mut msg_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(32);
    let reader_task = tokio::spawn(async move {
        loop {
            match transport::read_message(&mut reader).await {
                Ok(payload) => {
                    if msg_tx.send(payload).await.is_err() {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
    });

    // ---- 主循环：帧、输入、心跳、统计 ----
    let mut ping_seq = 0u32;
    let mut last_ping_sent = Instant::now();
    let mut ping_tick = tokio::time::interval(PING_INTERVAL);
    let mut stats_tick = tokio::time::interval(STATS_INTERVAL);
    let mut tick = tokio::time::interval(Duration::from_millis(50));

    let mut input_seq = 0u32;
    let mut pending_inputs: VecDeque<(u32, Instant)> = VecDeque::new();
    let mut latency_samples: VecDeque<f32> = VecDeque::new();
    let mut last_rtt_ms = 0.0f32;
    let mut last_decode_ms = 0.0f32;
    let mut window_frames = 0u32;
    let mut window_bytes = 0u64;
    let mut window_audio = 0u32;

    let result = loop {
        if stop.load(Ordering::Relaxed) {
            let release = ClientMsg::Input {
                seq: input_seq.wrapping_add(1),
                event: InputEvent::ReleaseAll,
            };
            let _ = transport::write_message(&mut writer, &encode_client(&release)).await;
            let bye = ClientMsg::Bye {
                reason: "用户断开".into(),
            };
            let _ = transport::write_message(&mut writer, &encode_client(&bye)).await;
            break Ok(());
        }

        tokio::select! {
            biased;
            payload = msg_rx.recv() => {
                let Some(payload) = payload else {
                    break Err(retry("主机关闭了连接"));
                };
                window_bytes += payload.len() as u64 + 4;
                let msg = match decode_server(&payload) {
                    Ok(msg) => msg,
                    Err(err) => break Err(retry(format!("解析消息失败: {err:#}"))),
                };
                match msg {
                    ServerMsg::FrameBegin { frame_id, width, height, strips, encode_ms, last_input_seq, .. } => {
                        while let Some(&(seq, sent)) = pending_inputs.front() {
                            if seq > last_input_seq {
                                break;
                            }
                            latency_samples.push_back(sent.elapsed().as_secs_f32() * 1000.0);
                            if latency_samples.len() > MAX_LATENCY_SAMPLES {
                                latency_samples.pop_front();
                            }
                            pending_inputs.pop_front();
                        }
                        let frame = match read_frame(&mut msg_rx, frame_id, width, height, strips, encode_ms, &mut window_bytes).await {
                            Ok(frame) => frame,
                            Err(err) => break Err(err),
                        };
                        match decode::decode(frame) {
                            Ok(decoded) => {
                                last_decode_ms = decoded.decode_ms;
                                window_frames += 1;
                                if let Err(TrySendError::Full(_)) = events.try_send(ClientEvent::Frame(Box::new(decoded))) {
                                    // UI 落后时丢弃该帧
                                }
                            }
                            Err(err) => eprintln!("[client] 解码失败: {err:#}"),
                        }
                    }
                    ServerMsg::Pong { seq: _ } => {
                        last_rtt_ms = last_ping_sent.elapsed().as_secs_f32() * 1000.0;
                    }
                    ServerMsg::Audio { data, .. } => {
                        window_audio += 1;
                        if audio_enabled.load(Ordering::Relaxed)
                            && let (Some(decoder), Some(player)) =
                                (&mut audio_decoder, &mut audio_player)
                            && let Ok(pcm) = decoder.decode(&data)
                        {
                            player.push(&pcm);
                        }
                    }
                    ServerMsg::Stats { .. } => {}
                    ServerMsg::Error { code, message } => {
                        break Err(fatal(format!("主机错误 {code:?}: {message}")));
                    }
                    other => break Err(retry(format!("收到意外消息: {other:?}"))),
                }
            }
            Some(event) = inputs.recv() => {
                {
                    input_seq = input_seq.wrapping_add(1);
                    pending_inputs.push_back((input_seq, Instant::now()));
                    if pending_inputs.len() > MAX_PENDING_INPUTS {
                        pending_inputs.pop_front();
                    }
                    let msg = ClientMsg::Input { seq: input_seq, event };
                    if let Err(err) = transport::write_message(&mut writer, &encode_client(&msg)).await {
                        break Err(retry(format!("发送输入失败: {err:#}")));
                    }
                }
            }
            _ = ping_tick.tick() => {
                ping_seq = ping_seq.wrapping_add(1);
                let ping = ClientMsg::Ping { seq: ping_seq };
                if let Err(err) = transport::write_message(&mut writer, &encode_client(&ping)).await {
                    break Err(retry(format!("发送 Ping 失败: {err:#}")));
                }
                last_ping_sent = Instant::now();
            }
            _ = stats_tick.tick() => {
                let elapsed = STATS_INTERVAL.as_secs_f32();
                let (p50, p95) = percentiles(&latency_samples);
                let _ = events.try_send(ClientEvent::Stats {
                    fps: window_frames as f32 / elapsed,
                    mbps: (window_bytes as f32 * 8.0) / 1_000_000.0 / elapsed,
                    rtt_ms: last_rtt_ms,
                    decode_ms: last_decode_ms,
                    input_p50_ms: p50,
                    input_p95_ms: p95,
                    input_samples: latency_samples.len() as u32,
                    audio_fps: window_audio as f32 / elapsed,
                });
                window_frames = 0;
                window_bytes = 0;
                window_audio = 0;
            }
            _ = tick.tick() => {}
        }
    };

    reader_task.abort();
    let _ = writer.shutdown().await;
    result
}

fn resolve(addr: &str) -> Result<SocketAddr, ConnectError> {
    let mut addrs = addr
        .to_socket_addrs()
        .map_err(|err| retry(format!("解析地址 {addr} 失败: {err}")))?;
    addrs
        .next()
        .ok_or_else(|| retry(format!("地址 {addr} 没有可用的 IP")))
}

/// 按 ID 连接时，证书指纹最近一次固定到的目标（供 UI 展示/测试）。
pub fn pin_target(config: &ClientConfig) -> String {
    if valid_instance_id(&config.addr) {
        format!("id:{}", config.addr)
    } else {
        config.addr.clone()
    }
}

async fn read_frame(
    msg_rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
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
        let Some(payload) = msg_rx.recv().await else {
            return Err(retry("帧传输中连接关闭"));
        };
        *window_bytes += payload.len() as u64 + 4;
        match decode_server(&payload).map_err(|err| retry(format!("解析条纹失败: {err:#}")))?
        {
            ServerMsg::Strip {
                frame_id: strip_frame,
                y,
                height: strip_height,
                data,
                ..
            } => {
                if strip_frame != frame_id {
                    return Err(retry(format!(
                        "条纹帧号 {strip_frame} 与帧 {frame_id} 不一致"
                    )));
                }
                total += data.len();
                if total > 64 * 1024 * 1024 {
                    return Err(retry("单帧数据超过 64 MiB"));
                }
                collected.push(EncodedStrip {
                    y,
                    height: strip_height,
                    data,
                    convert_ms: 0.0,
                    jpeg_ms: 0.0,
                });
                if collected.len() > strips as usize {
                    return Err(retry("条纹数量超过声明值"));
                }
            }
            ServerMsg::FrameEnd { frame_id: end_id } if end_id == frame_id => {
                if collected.is_empty() {
                    return Err(retry("帧没有条纹数据"));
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
            other => return Err(retry(format!("帧内收到意外消息: {other:?}"))),
        }
    }
}

fn percentiles(samples: &VecDeque<f32>) -> (f32, f32) {
    if samples.is_empty() {
        return (0.0, 0.0);
    }
    let mut sorted: Vec<f32> = samples.iter().copied().collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let index = |p: f32| -> usize { (((sorted.len() - 1) as f32) * p).round() as usize };
    (sorted[index(0.5)], sorted[index(0.95)])
}

/// 进程工作集（KB），用于压测统计。
pub fn rss_kb() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: 结构体清零后传入其自身大小；调用只写入该结构。
        let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: 当前进程句柄有效，counters 指针与大小正确。
        let ok =
            unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
        if ok != 0 {
            Some(counters.WorkingSetSize as u64 / 1024)
        } else {
            None
        }
    }
    #[cfg(not(windows))]
    {
        let text = std::fs::read_to_string("/proc/self/status").ok()?;
        text.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    }
}

/// 取 `[lo, hi]` 时间窗口内 RSS 的中位数（MB）。
fn rss_median(samples: &[(f32, u64)], lo: f32, hi: f32) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let end = samples.last()?.0;
    let mut values: Vec<f64> = samples
        .iter()
        .filter(|(t, _)| *t >= end * lo && *t <= end * hi)
        .map(|(_, kb)| *kb as f64 / 1024.0)
        .collect();
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    Some(values[values.len() / 2])
}

fn rss_drift(samples: &[(f32, u64)]) -> Option<(f64, f64, f64)> {
    if samples.len() < 2 {
        return None;
    }
    let min = samples.iter().map(|(_, kb)| *kb).min()? as f64 / 1024.0;
    let max = samples.iter().map(|(_, kb)| *kb).max()? as f64 / 1024.0;
    Some((min, max, (max - min) / min.max(1.0) * 100.0))
}

/// 无 GUI 压测：连接后运行指定秒数，统计帧率、RTT、输入延迟与内存漂移。
pub fn run_headless(config: ClientConfig, seconds: f32) -> anyhow::Result<()> {
    let store = Store::default_store().context("初始化数据目录失败")?;
    let data_dir = store.dir().to_path_buf();
    let (event_tx, event_rx) = crossbeam_channel::bounded(64);
    let (input_tx, input_rx) = tokio::sync::mpsc::channel(64);
    let stop = Arc::new(AtomicBool::new(false));
    let handle = spawn_with_store(config, store, event_tx, input_rx, Arc::clone(&stop));
    let _input_tx = input_tx;

    let started = Instant::now();
    let mut frames = 0u64;
    let mut last_stats: Option<(f32, f32, f32)> = None;
    let mut rss_samples: Vec<(f32, u64)> = Vec::new();
    let mut next_sample = Instant::now();
    let mut disconnects = 0u32;
    let mut path = "unknown";

    while started.elapsed().as_secs_f32() < seconds {
        match event_rx.recv_timeout(Duration::from_millis(500)) {
            Ok(ClientEvent::Frame(_)) => frames += 1,
            Ok(ClientEvent::Connected { path: actual, .. }) => path = actual,
            Ok(ClientEvent::Stats {
                rtt_ms,
                input_p95_ms,
                audio_fps,
                ..
            }) => last_stats = Some((rtt_ms, input_p95_ms, audio_fps)),
            Ok(ClientEvent::Disconnected { reason, .. }) => {
                disconnects += 1;
                warn!(error = %reason, "压测期间连接中断");
            }
            Ok(_) => {}
            Err(_) => {}
        }
        if Instant::now() >= next_sample {
            if let Some(kb) = rss_kb() {
                rss_samples.push((started.elapsed().as_secs_f32(), kb));
            }
            next_sample = Instant::now() + Duration::from_secs(5);
        }
    }

    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();

    if frames == 0 {
        anyhow::bail!("压测期间没有收到帧");
    }
    let elapsed = started.elapsed().as_secs_f32();
    let (rtt_ms, p95, audio_fps) = last_stats.unwrap_or((0.0, 0.0, 0.0));
    // 保存原始采样，便于复核
    let mut csv = String::from("seconds,rss_kb\n");
    for (t, kb) in &rss_samples {
        csv.push_str(&format!("{t:.1},{kb}\n"));
    }
    let csv_path = data_dir.join("client-rss.csv");
    let _ = std::fs::write(&csv_path, csv);

    let total = rss_drift(&rss_samples);
    let early = rss_median(&rss_samples, 0.10, 0.35);
    let late = rss_median(&rss_samples, 0.65, 1.00);
    let window_drift = match (early, late) {
        (Some(a), Some(b)) if a > 0.0 => Some((a, b, (b - a) / a * 100.0)),
        _ => None,
    };
    let fmt = |value: Option<(f64, f64, f64)>| match value {
        Some((min, max, drift)) => format!("{min:.1}–{max:.1} MB（漂移 {drift:.1}%）"),
        None => "采样不足".to_string(),
    };
    println!(
        "压测完成: {elapsed:.1}s，{frames} 帧（{:.1} fps），rtt {rtt_ms:.1} ms，输入 p95 {p95:.1} ms，音频 {audio_fps:.0} 包/秒，断线 {disconnects} 次，路径 {path}",
        frames as f32 / elapsed,
    );
    println!("客户端 RSS（全程 min–max）: {}", fmt(total));
    match window_drift {
        Some((a, b, drift)) => {
            println!("客户端 RSS（前段/后段中位数）: {a:.1} / {b:.1} MB，漂移 {drift:.1}%");
            if drift < 10.0 {
                println!("AC-12 客户端内存漂移: 通过 (<10%)");
            } else {
                println!("AC-12 客户端内存漂移: 超出 10%");
            }
        }
        None => println!("客户端 RSS 窗口采样不足"),
    }
    println!("客户端 RSS 采样: {}", csv_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_are_sorted_independent() {
        let mut samples = VecDeque::new();
        for value in [10.0, 30.0, 20.0, 50.0, 40.0] {
            samples.push_back(value);
        }
        let (p50, p95) = percentiles(&samples);
        assert!((p50 - 30.0).abs() < 0.01, "p50={p50}");
        assert!((p95 - 50.0).abs() < 0.01, "p95={p95}");
    }
}
