//! ID 服务：把 6–12 位数字 ID 映射到主机地址，供客户端按 ID 连接。
//!
//! 协议复用 QUIC + TLS 1.3（ALPN `opendesk-id/1`），但服务端证书不做固定：
//! ID 服务只承担「地址解析」，连接主机的安全仍由主机证书指纹 TOFU 保证。
//! 注册带租约（默认 45 s），主机每 10 s 续约；同一 ID 由首个注册者的 secret 保护，
//! 有效期内其他 secret 注册同一 ID 会被拒绝。
//!
//! 三种角色：
//! - [`start_server`] / [`run_server`]：ID 服务（`opendesk id-server`）；
//! - [`spawn_registrar`]：主机后台上报 `ID -> 主机地址`；
//! - [`lookup`]：客户端把 ID 解析成 `ip:port`。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use quinn::{Endpoint, RecvStream, SendStream};

use crate::config::{Store, random_bytes, valid_instance_id};
use crate::protocol::{Reader, Writer};
use crate::ticket::{self, ROLE_CLIENT, ROLE_HOST};
use crate::transport;

/// ID 服务应用层 ALPN（与画面会话的 `opendesk/1` 区分）。
pub const ALPN: &[u8] = b"opendesk-id/1";
/// 默认 ID 服务端口。
pub const DEFAULT_PORT: u16 = 47821;
/// 注册租约与续约间隔。
const LEASE: Duration = Duration::from_secs(45);
const RENEW: Duration = Duration::from_secs(10);

#[derive(Debug)]
enum Request {
    Register {
        id: String,
        port: u16,
        secret: String,
    },
    Lookup {
        id: String,
    },
    /// 主机上报中继会话 ID（反向隧道已分配）。
    SetRelaySession {
        id: String,
        secret: String,
        session_id: u64,
    },
    /// 主机申请中继票据。
    HostTicket {
        id: String,
        secret: String,
    },
    /// 客户端按 ID 查询中继信息。
    LookupRelay {
        id: String,
    },
    /// 主机持久控制连接：上报媒体端点的公网映射并接收打洞通知。
    Control {
        id: String,
        secret: String,
        port: u16,
    },
    /// 客户端按 ID 查询直连候选 + 中继信息。
    LookupPunch {
        id: String,
    },
    /// 客户端请求主机向其观察地址发送打洞探测。
    Punch {
        id: String,
    },
}

#[derive(Debug)]
enum Response {
    Ok,
    Found(String),
    NotFound,
    Conflict,
    HostTicket(String),
    FoundRelay {
        addr: String,
        relay_addr: String,
        relay_tcp_addr: String,
        session_id: u64,
        ticket: String,
    },
    ControlOk {
        public_addr: String,
    },
    FoundPunch {
        candidates: Vec<String>,
        relay_addr: String,
        relay_tcp_addr: String,
        session_id: u64,
        ticket: String,
    },
    PunchAccepted,
    PunchUnavailable,
    PunchNotify {
        client_addr: String,
    },
}

#[derive(Clone)]
struct Entry {
    ip: IpAddr,
    port: u16,
    secret: String,
    seen: Instant,
    relay_session: Option<u64>,
    /// 主机媒体端点经 NAT 后的公网地址（来自 Control 连接）。
    public_addr: Option<SocketAddr>,
}

/// 某个 ID 当前有效的 Control 连接；token 用于避免旧连接清理时误删新连接。
struct ControlEntry {
    token: u64,
    sender: tokio::sync::mpsc::Sender<Vec<u8>>,
}

/// ID 服务侧的中继配置（票据签名 secret 与中继一致）。
#[derive(Debug, Clone)]
pub struct IdRelay {
    pub addr: String,
    pub tcp_addr: String,
    pub secret: String,
}

/// 主机侧注册结果，用于 GUI/CLI 状态展示。
#[derive(Debug, Clone)]
pub enum RegisterStatus {
    Registered,
    Failed(String),
}

fn encode_request(request: &Request) -> Vec<u8> {
    match request {
        Request::Register { id, port, secret } => {
            let mut w = Writer::new(1);
            w.string(id).u16(*port).string(secret);
            w.into_bytes()
        }
        Request::Lookup { id } => {
            let mut w = Writer::new(2);
            w.string(id);
            w.into_bytes()
        }
        Request::SetRelaySession {
            id,
            secret,
            session_id,
        } => {
            let mut w = Writer::new(3);
            w.string(id).string(secret).u64(*session_id);
            w.into_bytes()
        }
        Request::HostTicket { id, secret } => {
            let mut w = Writer::new(4);
            w.string(id).string(secret);
            w.into_bytes()
        }
        Request::LookupRelay { id } => {
            let mut w = Writer::new(5);
            w.string(id);
            w.into_bytes()
        }
        Request::Control { id, secret, port } => {
            let mut w = Writer::new(6);
            w.string(id).string(secret).u16(*port);
            w.into_bytes()
        }
        Request::LookupPunch { id } => {
            let mut w = Writer::new(7);
            w.string(id);
            w.into_bytes()
        }
        Request::Punch { id } => {
            let mut w = Writer::new(8);
            w.string(id);
            w.into_bytes()
        }
    }
}

fn decode_request(data: &[u8]) -> Result<Request> {
    let mut r = Reader::new(data);
    let request = match r.u8()? {
        1 => Request::Register {
            id: r.string(64)?,
            port: r.u16()?,
            secret: r.string(256)?,
        },
        2 => Request::Lookup { id: r.string(64)? },
        3 => Request::SetRelaySession {
            id: r.string(64)?,
            secret: r.string(256)?,
            session_id: r.u64()?,
        },
        4 => Request::HostTicket {
            id: r.string(64)?,
            secret: r.string(256)?,
        },
        5 => Request::LookupRelay { id: r.string(64)? },
        6 => Request::Control {
            id: r.string(64)?,
            secret: r.string(256)?,
            port: r.u16()?,
        },
        7 => Request::LookupPunch { id: r.string(64)? },
        8 => Request::Punch { id: r.string(64)? },
        other => bail!("未知 ID 请求类型 {other}"),
    };
    r.finish()?;
    Ok(request)
}

fn encode_response(response: &Response) -> Vec<u8> {
    match response {
        Response::Ok => Writer::new(1).into_bytes(),
        Response::Found(addr) => {
            let mut w = Writer::new(2);
            w.string(addr);
            w.into_bytes()
        }
        Response::NotFound => Writer::new(3).into_bytes(),
        Response::Conflict => Writer::new(4).into_bytes(),
        Response::HostTicket(ticket) => {
            let mut w = Writer::new(5);
            w.string(ticket);
            w.into_bytes()
        }
        Response::FoundRelay {
            addr,
            relay_addr,
            relay_tcp_addr,
            session_id,
            ticket,
        } => {
            let mut w = Writer::new(6);
            w.string(addr)
                .string(relay_addr)
                .string(relay_tcp_addr)
                .u64(*session_id)
                .string(ticket);
            w.into_bytes()
        }
        Response::ControlOk { public_addr } => {
            let mut w = Writer::new(7);
            w.string(public_addr);
            w.into_bytes()
        }
        Response::FoundPunch {
            candidates,
            relay_addr,
            relay_tcp_addr,
            session_id,
            ticket,
        } => {
            let mut w = Writer::new(8);
            w.u16(candidates.len().min(u16::MAX as usize) as u16);
            for candidate in candidates {
                w.string(candidate);
            }
            w.string(relay_addr)
                .string(relay_tcp_addr)
                .u64(*session_id)
                .string(ticket);
            w.into_bytes()
        }
        Response::PunchAccepted => Writer::new(9).into_bytes(),
        Response::PunchUnavailable => Writer::new(10).into_bytes(),
        Response::PunchNotify { client_addr } => {
            let mut w = Writer::new(11);
            w.string(client_addr);
            w.into_bytes()
        }
    }
}

fn decode_response(data: &[u8]) -> Result<Response> {
    let mut r = Reader::new(data);
    let response = match r.u8()? {
        1 => Response::Ok,
        2 => Response::Found(r.string(128)?),
        3 => Response::NotFound,
        4 => Response::Conflict,
        5 => Response::HostTicket(r.string(4096)?),
        6 => Response::FoundRelay {
            addr: r.string(128)?,
            relay_addr: r.string(128)?,
            relay_tcp_addr: r.string(128)?,
            session_id: r.u64()?,
            ticket: r.string(4096)?,
        },
        7 => Response::ControlOk {
            public_addr: r.string(128)?,
        },
        8 => {
            let count = r.u16()? as usize;
            let mut candidates = Vec::with_capacity(count);
            for _ in 0..count {
                candidates.push(r.string(128)?);
            }
            Response::FoundPunch {
                candidates,
                relay_addr: r.string(128)?,
                relay_tcp_addr: r.string(128)?,
                session_id: r.u64()?,
                ticket: r.string(4096)?,
            }
        }
        9 => Response::PunchAccepted,
        10 => Response::PunchUnavailable,
        11 => Response::PunchNotify {
            client_addr: r.string(128)?,
        },
        other => bail!("未知 ID 响应类型 {other}"),
    };
    r.finish()?;
    Ok(response)
}

/// 已启动的 ID 服务。
pub struct IdServer {
    pub local_addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<Result<()>>,
}

impl IdServer {
    /// 请求停止（服务在数百毫秒内退出）。
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// 等待服务线程结束（不主动停止；需要停止时先调用 [`IdServer::stop`]）。
    pub fn join(self) -> Result<()> {
        match self.join.join() {
            Ok(result) => result,
            Err(_) => bail!("ID 服务线程 panic"),
        }
    }
}

/// 启动 ID 服务并返回监听地址（`port = 0` 时由系统分配）。
pub fn start_server(
    store: &Store,
    bind: &str,
    port: u16,
    stop: Arc<AtomicBool>,
    relay: Option<IdRelay>,
) -> Result<IdServer> {
    transport::install_crypto_provider();

    let cert = transport::load_or_create_cert(&store.dir().join("id-server"))?;
    let mut server_config = transport::server_config_with_alpn(&cert, ALPN)?;
    server_config.transport_config(Arc::new(id_transport_config()));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("创建 ID 服务运行时失败")?;

    let endpoint = {
        let _enter = runtime.enter();
        let addr: SocketAddr = crate::config::socket_addr(bind, port)?;
        Endpoint::server(server_config, addr).with_context(|| format!("无法监听 {addr}"))?
    };
    let local_addr = endpoint.local_addr().context("读取 ID 服务监听地址失败")?;

    let stop_for_thread = Arc::clone(&stop);
    let join = thread::Builder::new()
        .name("opendesk-id-server".into())
        .spawn(move || {
            runtime.block_on(serve(endpoint, stop_for_thread, relay))?;
            Ok(())
        })
        .context("无法创建 ID 服务线程")?;

    Ok(IdServer {
        local_addr,
        stop,
        join,
    })
}

/// 启动 ID 服务（阻塞，Ctrl+C 退出）。
pub fn run_server(bind: String, port: u16, relay: Option<IdRelay>) -> Result<()> {
    let store = Store::default_store()?;
    let stop = Arc::new(AtomicBool::new(false));
    let cert = transport::load_or_create_cert(&store.dir().join("id-server"))?;
    let server = start_server(&store, &bind, port, stop, relay)?;
    println!(
        "opendesk id-server 监听 {}（QUIC/TLS，ALPN {}）",
        server.local_addr,
        String::from_utf8_lossy(ALPN)
    );
    println!(
        "ID 服务证书指纹: {}",
        crate::config::hex_encode(&cert.fingerprint)
    );
    println!(
        "使用方式: 主机 `opendesk host --id`（或 GUI 开始共享），客户端 `opendesk connect <ID>`"
    );
    server.join()
}

fn id_transport_config() -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    config.keep_alive_interval(Some(Duration::from_secs(5)));
    config.max_idle_timeout(Some(quinn::VarInt::from_u32(15_000).into()));
    config
}

async fn serve(endpoint: Endpoint, stop: Arc<AtomicBool>, relay: Option<IdRelay>) -> Result<()> {
    let entries: Arc<Mutex<HashMap<String, Entry>>> = Arc::new(Mutex::new(HashMap::new()));
    let controls: Arc<Mutex<HashMap<String, ControlEntry>>> = Arc::new(Mutex::new(HashMap::new()));
    let punch_limits: Arc<Mutex<HashMap<String, Vec<Instant>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let relay = relay.map(Arc::new);
    let shutdown = Arc::new(tokio::sync::Notify::new());

    // 用通知而不是「select + 定时器」等待停止：避免每 200 ms 丢弃一次 accept future，
    // 导致刚到达的 QUIC 握手被取消（表现为客户端 5 s 超时）。
    {
        let shutdown = Arc::clone(&shutdown);
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            shutdown.notify_one();
        });
    }

    loop {
        tokio::select! {
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else {
                    break;
                };
                let entries = Arc::clone(&entries);
                let controls = Arc::clone(&controls);
                let punch_limits = Arc::clone(&punch_limits);
                let relay = relay.clone();
                // 每个连接独立任务：握手与请求处理都不占用 accept 循环
                tokio::spawn(async move {
                    match incoming.await {
                        Ok(conn) => {
                            if let Err(err) =
                                handle(conn, entries, controls, punch_limits, relay).await
                            {
                                eprintln!("[id] 请求处理失败: {err:#}");
                            }
                        }
                        Err(err) => eprintln!("[id] 握手失败: {err}"),
                    }
                });
            }
            _ = shutdown.notified() => break,
        }
    }
    endpoint.close(0u32.into(), b"shutdown");
    Ok(())
}

async fn handle(
    conn: quinn::Connection,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    controls: Arc<Mutex<HashMap<String, ControlEntry>>>,
    punch_limits: Arc<Mutex<HashMap<String, Vec<Instant>>>>,
    relay: Option<Arc<IdRelay>>,
) -> Result<()> {
    let (mut send, mut recv): (SendStream, RecvStream) =
        conn.accept_bi().await.context("接受请求流失败")?;
    let payload = transport::read_message(&mut recv)
        .await
        .context("读取 ID 请求失败")?;
    let request = decode_request(&payload)?;

    if let Request::Control { id, secret, port } = request {
        return handle_control(conn, send, recv, id, secret, port, entries, controls).await;
    }

    let response = match request {
        Request::Register { id, port, secret } => {
            if !valid_instance_id(&id) || port == 0 {
                Response::Conflict
            } else {
                let ip = conn.remote_address().ip();
                let mut map = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
                match map.get(&id) {
                    Some(entry) if entry.seen.elapsed() < LEASE && entry.secret != secret => {
                        Response::Conflict
                    }
                    existing => {
                        // 仅在同一 secret 且租约仍有效时保留中继会话与公网映射
                        let (relay_session, public_addr) = carry_over(existing, &secret);
                        map.insert(
                            id,
                            Entry {
                                ip,
                                port,
                                secret,
                                seen: Instant::now(),
                                relay_session,
                                public_addr,
                            },
                        );
                        Response::Ok
                    }
                }
            }
        }
        Request::Lookup { id } => {
            let map = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
            match map.get(&id) {
                Some(entry) if entry.seen.elapsed() < LEASE => {
                    Response::Found(format_addr(entry.ip, entry.port))
                }
                _ => Response::NotFound,
            }
        }
        Request::SetRelaySession {
            id,
            secret,
            session_id,
        } => {
            let mut map = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
            match map.get_mut(&id) {
                Some(entry) if entry.secret == secret && entry.seen.elapsed() < LEASE => {
                    entry.relay_session = Some(session_id);
                    Response::Ok
                }
                Some(_) => Response::Conflict,
                None => Response::NotFound,
            }
        }
        Request::HostTicket { id, secret } => match relay.as_ref() {
            None => Response::Conflict,
            Some(relay) => {
                let entries = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
                match entries.get(&id) {
                    Some(entry) if entry.secret == secret && entry.seen.elapsed() < LEASE => {
                        let ticket =
                            ticket::Ticket::new(&id, ROLE_HOST, None, 300).sign(&relay.secret)?;
                        Response::HostTicket(ticket)
                    }
                    Some(_) => Response::Conflict,
                    None => Response::NotFound,
                }
            }
        },
        Request::LookupRelay { id } => match relay.as_ref() {
            None => Response::Conflict,
            Some(relay) => {
                let entries = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
                match entries.get(&id) {
                    Some(entry) if entry.seen.elapsed() < LEASE => match entry.relay_session {
                        Some(session_id) => {
                            let ticket =
                                ticket::Ticket::new(&id, ROLE_CLIENT, Some(session_id), 60)
                                    .sign(&relay.secret)?;
                            Response::FoundRelay {
                                addr: format_addr(entry.ip, entry.port),
                                relay_addr: relay.addr.clone(),
                                relay_tcp_addr: relay.tcp_addr.clone(),
                                session_id,
                                ticket,
                            }
                        }
                        None => Response::NotFound,
                    },
                    _ => Response::NotFound,
                }
            }
        },
        Request::LookupPunch { id } => {
            let entries = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
            match entries.get(&id) {
                Some(entry) if entry.seen.elapsed() < LEASE => {
                    let mut candidates = Vec::new();
                    if let Some(public_addr) = entry.public_addr {
                        candidates.push(public_addr.to_string());
                    }
                    let direct = format_addr(entry.ip, entry.port);
                    if !candidates.iter().any(|candidate| candidate == &direct) {
                        candidates.push(direct);
                    }
                    let (relay_addr, relay_tcp_addr, session_id, ticket) =
                        match (relay.as_ref(), entry.relay_session) {
                            (Some(relay), Some(session_id)) => {
                                let ticket =
                                    ticket::Ticket::new(&id, ROLE_CLIENT, Some(session_id), 60)
                                        .sign(&relay.secret)?;
                                (
                                    relay.addr.clone(),
                                    relay.tcp_addr.clone(),
                                    session_id,
                                    ticket,
                                )
                            }
                            _ => (String::new(), String::new(), 0, String::new()),
                        };
                    Response::FoundPunch {
                        candidates,
                        relay_addr,
                        relay_tcp_addr,
                        session_id,
                        ticket,
                    }
                }
                _ => Response::NotFound,
            }
        }
        Request::Punch { id } => {
            if !allow_punch(&punch_limits, &id) {
                Response::PunchUnavailable
            } else {
                let client_addr = conn.remote_address().to_string();
                let sender = controls
                    .lock()
                    .map_err(|_| anyhow::anyhow!("ID 控制表锁损坏"))?
                    .get(&id)
                    .map(|entry| entry.sender.clone());
                match sender {
                    Some(sender) => {
                        let notify = encode_response(&Response::PunchNotify { client_addr });
                        match sender.try_send(notify) {
                            Ok(()) => Response::PunchAccepted,
                            Err(_) => Response::PunchUnavailable,
                        }
                    }
                    None => Response::PunchUnavailable,
                }
            }
        }
        Request::Control { .. } => unreachable!("Control 已在前面单独处理"),
    };
    transport::write_message(&mut send, &encode_response(&response)).await?;
    let _ = send.finish();
    // 给 QUIC 一点时间把响应真正发出去，再关闭连接
    tokio::time::sleep(Duration::from_millis(50)).await;
    conn.close(0u32.into(), b"done");
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_control(
    conn: quinn::Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    id: String,
    secret: String,
    port: u16,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    controls: Arc<Mutex<HashMap<String, ControlEntry>>>,
) -> Result<()> {
    let public_addr = conn.remote_address();
    let status = {
        let mut map = entries.lock().map_err(|_| anyhow::anyhow!("ID 表锁损坏"))?;
        match map.get_mut(&id) {
            Some(entry) if entry.secret == secret && entry.seen.elapsed() < LEASE => {
                entry.public_addr = Some(public_addr);
                entry.port = port;
                entry.seen = Instant::now();
                0u8
            }
            Some(_) => 1,
            None => 2,
        }
    };
    if status != 0 {
        let response = if status == 1 {
            Response::Conflict
        } else {
            Response::NotFound
        };
        let payload = encode_response(&response);
        transport::write_message(&mut send, &payload).await?;
        let _ = send.finish();
        return Ok(());
    }

    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(8);
    let control_token = u64::from_le_bytes(random_bytes(8).try_into().unwrap_or_default());
    controls
        .lock()
        .map_err(|_| anyhow::anyhow!("ID 控制表锁损坏"))?
        .insert(
            id.clone(),
            ControlEntry {
                token: control_token,
                sender: tx,
            },
        );
    let payload = encode_response(&Response::ControlOk {
        public_addr: public_addr.to_string(),
    });
    transport::write_message(&mut send, &payload)
        .await
        .context("发送 ControlOk 失败")?;

    loop {
        tokio::select! {
            Some(message) = rx.recv() => {
                if transport::write_message(&mut send, &message).await.is_err() {
                    break;
                }
            }
            incoming = transport::read_message(&mut recv) => {
                match incoming {
                    Ok(payload) => {
                        if let Ok(Request::Control { .. }) = decode_request(&payload) {
                            // 续约：刷新租约与公网映射
                            if let Ok(mut map) = entries.lock()
                                && let Some(entry) = map.get_mut(&id)
                                && entry.secret == secret
                            {
                                entry.public_addr = Some(public_addr);
                                entry.seen = Instant::now();
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
        }
    }
    let mut map = controls
        .lock()
        .map_err(|_| anyhow::anyhow!("ID 控制表锁损坏"))?;
    if map
        .get(&id)
        .is_some_and(|entry| entry.token == control_token)
    {
        map.remove(&id);
    }
    drop(map);
    let _ = send.finish();
    Ok(())
}

fn carry_over(existing: Option<&Entry>, secret: &str) -> (Option<u64>, Option<SocketAddr>) {
    match existing {
        Some(entry) if entry.secret == secret && entry.seen.elapsed() < LEASE => {
            (entry.relay_session, entry.public_addr)
        }
        _ => (None, None),
    }
}

fn allow_punch(limits: &Mutex<HashMap<String, Vec<Instant>>>, id: &str) -> bool {
    let Ok(mut map) = limits.lock() else {
        return false;
    };
    let now = Instant::now();
    let times = map.entry(id.to_string()).or_default();
    times.retain(|time| now.duration_since(*time) < Duration::from_secs(60));
    if times.len() >= 6 {
        return false;
    }
    times.push(now);
    true
}

fn format_addr(ip: IpAddr, port: u16) -> String {
    if ip.is_ipv6() {
        format!("[{ip}]:{port}")
    } else {
        format!("{ip}:{port}")
    }
}

/// 主机侧：定期向 ID 服务注册 `id -> port`，直到 `stop` 置位。
///
/// `notify` 可选：每次注册成功后回调 `Registered`，失败时回调 `Failed`（GUI 状态展示）。
pub fn spawn_registrar(
    server: String,
    id: String,
    secret: String,
    port: u16,
    stop: Arc<AtomicBool>,
    notify: Option<Box<dyn Fn(RegisterStatus) + Send>>,
) -> thread::JoinHandle<()> {
    thread::Builder::new()
        .name("opendesk-id-registrar".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    eprintln!("[id] 创建注册运行时失败: {err}");
                    if let Some(notify) = &notify {
                        notify(RegisterStatus::Failed(format!("创建注册运行时失败: {err}")));
                    }
                    return;
                }
            };
            runtime.block_on(async move {
                loop {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let status = match register_once(&server, &id, &secret, port).await {
                        Ok(()) => {
                            eprintln!("[id] 已注册 {id} -> :{port}（{server}）");
                            RegisterStatus::Registered
                        }
                        Err(err) => {
                            eprintln!("[id] 注册失败: {err:#}");
                            RegisterStatus::Failed(format!("{err:#}"))
                        }
                    };
                    if let Some(notify) = &notify {
                        notify(status);
                    }
                    let deadline = Instant::now() + RENEW;
                    while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                }
            });
        })
        .expect("无法创建 ID 注册线程")
}

async fn query(server: &str, request: &[u8]) -> Result<Vec<u8>> {
    let endpoint = transport::client_endpoint()?;
    query_with_endpoint(&endpoint, server, request).await
}

async fn query_with_endpoint(endpoint: &Endpoint, server: &str, request: &[u8]) -> Result<Vec<u8>> {
    let (client_config, _) = transport::client_config_with_alpn(ALPN)?;
    let addr: SocketAddr = server
        .parse()
        .with_context(|| format!("ID 服务地址 {server} 非法"))?;
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect_with(client_config, addr, transport::SERVER_NAME)?,
    )
    .await
    .map_err(|_| anyhow::anyhow!("连接 ID 服务超时"))?
    .context("连接 ID 服务失败")?;
    let (mut send, mut recv) = conn.open_bi().await?;
    transport::write_message(&mut send, request).await?;
    let payload = transport::read_message(&mut recv).await?;
    Ok(payload)
}

async fn register_once(server: &str, id: &str, secret: &str, port: u16) -> Result<()> {
    let request = encode_request(&Request::Register {
        id: id.to_string(),
        port,
        secret: secret.to_string(),
    });
    let payload = query(server, &request).await?;
    let response = decode_response(&payload)?;
    match response {
        Response::Ok => Ok(()),
        Response::Conflict => bail!("ID {id} 已被占用（secret 不匹配）"),
        other => bail!("注册返回异常响应: {other:?}"),
    }
}

/// 客户端侧：按 ID 查询主机地址（阻塞；CLI/测试用）。
pub fn lookup(server: &str, id: &str) -> Result<Option<String>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("创建 ID 查询运行时失败")?;
    runtime.block_on(async { lookup_once(server, id).await })
}

/// 客户端侧：按 ID 查询主机地址（异步，供已在 tokio 运行时内调用）。
pub async fn lookup_async(server: &str, id: &str) -> Result<Option<String>> {
    lookup_once(server, id).await
}

async fn lookup_once(server: &str, id: &str) -> Result<Option<String>> {
    if !valid_instance_id(id) {
        bail!("ID 必须是 6–12 位数字");
    }
    let request = encode_request(&Request::Lookup { id: id.to_string() });
    let payload = query(server, &request).await?;
    match decode_response(&payload)? {
        Response::Found(addr) => Ok(Some(addr)),
        Response::NotFound => Ok(None),
        other => bail!("查询返回异常响应: {other:?}"),
    }
}

/// ID 服务返回的中继连接信息。
#[derive(Debug, Clone)]
pub struct RelayEndpoint {
    pub addr: String,
    pub relay_addr: String,
    pub relay_tcp_addr: String,
    pub session_id: u64,
    pub ticket: String,
}

/// 客户端侧：按 ID 查询中继信息（阻塞）。
pub fn lookup_relay(server: &str, id: &str) -> Result<Option<RelayEndpoint>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("创建中继查询运行时失败")?;
    runtime.block_on(async { lookup_relay_once(server, id).await })
}

/// 客户端侧：按 ID 查询中继信息（异步）。
pub async fn lookup_relay_async(server: &str, id: &str) -> Result<Option<RelayEndpoint>> {
    lookup_relay_once(server, id).await
}

async fn lookup_relay_once(server: &str, id: &str) -> Result<Option<RelayEndpoint>> {
    if !valid_instance_id(id) {
        bail!("ID 必须是 6–12 位数字");
    }
    let request = encode_request(&Request::LookupRelay { id: id.to_string() });
    let payload = query(server, &request).await?;
    match decode_response(&payload)? {
        Response::FoundRelay {
            addr,
            relay_addr,
            relay_tcp_addr,
            session_id,
            ticket,
        } => Ok(Some(RelayEndpoint {
            addr,
            relay_addr,
            relay_tcp_addr,
            session_id,
            ticket,
        })),
        Response::NotFound => Ok(None),
        other => bail!("中继查询返回异常响应: {other:?}"),
    }
}

/// 主机侧：申请中继票据（阻塞）。
pub fn host_ticket(server: &str, id: &str, secret: &str) -> Result<String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("创建中继票据运行时失败")?;
    runtime.block_on(async { host_ticket_once(server, id, secret).await })
}

/// 主机侧：申请中继票据（异步）。
pub async fn host_ticket_async(server: &str, id: &str, secret: &str) -> Result<String> {
    host_ticket_once(server, id, secret).await
}

async fn host_ticket_once(server: &str, id: &str, secret: &str) -> Result<String> {
    let request = encode_request(&Request::HostTicket {
        id: id.to_string(),
        secret: secret.to_string(),
    });
    let payload = query(server, &request).await?;
    match decode_response(&payload)? {
        Response::HostTicket(ticket) => Ok(ticket),
        Response::NotFound => bail!("ID {id} 未注册"),
        Response::Conflict => bail!("ID {id} 的 secret 不匹配或未启用中继"),
        other => bail!("申请中继票据返回异常响应: {other:?}"),
    }
}

/// 主机侧：上报中继会话 ID（阻塞）。
pub fn set_relay_session(server: &str, id: &str, secret: &str, session_id: u64) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("创建中继会话上报运行时失败")?;
    runtime.block_on(async { set_relay_session_once(server, id, secret, session_id).await })
}

/// 主机侧：上报中继会话 ID（异步）。
pub async fn set_relay_session_async(
    server: &str,
    id: &str,
    secret: &str,
    session_id: u64,
) -> Result<()> {
    set_relay_session_once(server, id, secret, session_id).await
}

async fn set_relay_session_once(
    server: &str,
    id: &str,
    secret: &str,
    session_id: u64,
) -> Result<()> {
    let request = encode_request(&Request::SetRelaySession {
        id: id.to_string(),
        secret: secret.to_string(),
        session_id,
    });
    let payload = query(server, &request).await?;
    match decode_response(&payload)? {
        Response::Ok => Ok(()),
        Response::NotFound => bail!("ID {id} 未注册"),
        Response::Conflict => bail!("ID {id} 的 secret 不匹配"),
        other => bail!("上报中继会话返回异常响应: {other:?}"),
    }
}

/// 客户端按 ID 查询到的直连候选与中继信息。
#[derive(Debug, Clone)]
pub struct PunchInfo {
    pub candidates: Vec<String>,
    pub relay: Option<RelayEndpoint>,
}

/// 客户端侧：查询直连候选 + 中继票据（使用调用方的媒体端点，保证观察地址一致）。
pub async fn lookup_punch(
    endpoint: &Endpoint,
    server: &str,
    id: &str,
) -> Result<Option<PunchInfo>> {
    if !valid_instance_id(id) {
        bail!("ID 必须是 6–12 位数字");
    }
    let request = encode_request(&Request::LookupPunch { id: id.to_string() });
    let payload = query_with_endpoint(endpoint, server, &request).await?;
    match decode_response(&payload)? {
        Response::FoundPunch {
            candidates,
            relay_addr,
            relay_tcp_addr,
            session_id,
            ticket,
        } => {
            let relay = if !relay_addr.is_empty() && session_id != 0 && !ticket.is_empty() {
                Some(RelayEndpoint {
                    addr: candidates.first().cloned().unwrap_or_default(),
                    relay_addr,
                    relay_tcp_addr,
                    session_id,
                    ticket,
                })
            } else {
                None
            };
            Ok(Some(PunchInfo { candidates, relay }))
        }
        Response::NotFound => Ok(None),
        other => bail!("打洞查询返回异常响应: {other:?}"),
    }
}

/// 客户端侧：请求主机向本连接观察地址发送打洞探测。
pub async fn request_punch(endpoint: &Endpoint, server: &str, id: &str) -> Result<bool> {
    let request = encode_request(&Request::Punch { id: id.to_string() });
    let payload = query_with_endpoint(endpoint, server, &request).await?;
    match decode_response(&payload)? {
        Response::PunchAccepted => Ok(true),
        Response::PunchUnavailable | Response::NotFound => Ok(false),
        other => bail!("打洞请求返回异常响应: {other:?}"),
    }
}

/// 主机侧持久控制连接。
pub struct ControlLink {
    pub public_addr: SocketAddr,
    pub send: SendStream,
    pub recv: RecvStream,
}

/// 主机侧：建立持久控制连接（使用媒体端点，ID 服务看到的就是媒体公网映射）。
pub async fn open_control(
    endpoint: &Endpoint,
    server: &str,
    id: &str,
    secret: &str,
    port: u16,
) -> Result<ControlLink> {
    let (client_config, _) = transport::client_config_with_alpn(ALPN)?;
    let addr: SocketAddr = server
        .parse()
        .with_context(|| format!("ID 服务地址 {server} 非法"))?;
    let conn = tokio::time::timeout(
        Duration::from_secs(5),
        endpoint.connect_with(client_config, addr, transport::SERVER_NAME)?,
    )
    .await
    .map_err(|_| anyhow::anyhow!("连接 ID 服务超时"))?
    .context("连接 ID 服务失败")?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let request = encode_request(&Request::Control {
        id: id.to_string(),
        secret: secret.to_string(),
        port,
    });
    transport::write_message(&mut send, &request).await?;
    let payload = transport::read_message(&mut recv).await?;
    match decode_response(&payload)? {
        Response::ControlOk { public_addr } => Ok(ControlLink {
            public_addr: public_addr
                .parse()
                .with_context(|| format!("ID 服务返回的公网地址 {public_addr} 非法"))?,
            send,
            recv,
        }),
        Response::NotFound => bail!("ID {id} 尚未注册"),
        Response::Conflict => bail!("ID {id} 的 secret 不匹配"),
        other => bail!("控制连接返回异常响应: {other:?}"),
    }
}

/// 主机侧：续约控制连接（刷新租约与公网映射）。
pub async fn renew_control(
    link: &mut ControlLink,
    id: &str,
    secret: &str,
    port: u16,
) -> Result<()> {
    let request = encode_request(&Request::Control {
        id: id.to_string(),
        secret: secret.to_string(),
        port,
    });
    transport::write_message(&mut link.send, &request).await
}

/// 主机侧：读取 ID 服务推送的打洞通知，返回客户端观察地址。
pub async fn read_punch(link: &mut ControlLink) -> Result<SocketAddr> {
    let payload = transport::read_message(&mut link.recv).await?;
    match decode_response(&payload)? {
        Response::PunchNotify { client_addr } => client_addr
            .parse()
            .with_context(|| format!("打洞通知地址 {client_addr} 非法")),
        other => bail!("控制连接收到意外消息: {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv6_candidates_are_bracketed() {
        let ip: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(format_addr(ip, 47820), "[2001:db8::1]:47820");
        assert_eq!(
            crate::config::socket_addr("::1", 47820)
                .unwrap()
                .to_string(),
            "[::1]:47820"
        );
    }

    #[test]
    fn expired_entry_does_not_carry_relay_state() {
        let secret = "00".repeat(32);
        let public_addr: SocketAddr = "203.0.113.5:60000".parse().unwrap();
        let entry = Entry {
            ip: "127.0.0.1".parse().unwrap(),
            port: 47820,
            secret: secret.clone(),
            seen: Instant::now(),
            relay_session: Some(42),
            public_addr: Some(public_addr),
        };
        assert_eq!(
            carry_over(Some(&entry), &secret),
            (Some(42), Some(public_addr))
        );
        assert_eq!(carry_over(Some(&entry), "ff"), (None, None));

        let expired = Entry {
            seen: Instant::now() - Duration::from_secs(60),
            ..entry
        };
        assert_eq!(carry_over(Some(&expired), &secret), (None, None));
    }

    #[test]
    fn punch_requests_are_rate_limited_per_id() {
        let limits: Mutex<HashMap<String, Vec<Instant>>> = Mutex::new(HashMap::new());
        for _ in 0..6 {
            assert!(allow_punch(&limits, "123456789"));
        }
        assert!(!allow_punch(&limits, "123456789"), "第 7 次应被限速");
        assert!(allow_punch(&limits, "987654321"), "其他 ID 不受影响");
    }

    #[test]
    fn id_validation() {
        assert!(valid_instance_id("123456789"));
        assert!(!valid_instance_id("12345"));
        assert!(!valid_instance_id("12345678901a"));
        assert!(!valid_instance_id(""));
    }

    #[test]
    fn request_response_roundtrip() {
        let requests = [
            Request::Register {
                id: "123456789".into(),
                port: 47820,
                secret: "abc".into(),
            },
            Request::Lookup {
                id: "123456789".into(),
            },
            Request::SetRelaySession {
                id: "123456789".into(),
                secret: "abc".into(),
                session_id: 7,
            },
            Request::HostTicket {
                id: "123456789".into(),
                secret: "abc".into(),
            },
            Request::LookupRelay {
                id: "123456789".into(),
            },
            Request::Control {
                id: "123456789".into(),
                secret: "abc".into(),
                port: 47820,
            },
            Request::LookupPunch {
                id: "123456789".into(),
            },
            Request::Punch {
                id: "123456789".into(),
            },
        ];
        for request in requests {
            let bytes = encode_request(&request);
            assert!(decode_request(&bytes).is_ok());
        }
        for response in [
            Response::Ok,
            Response::Found("10.0.0.2:47820".into()),
            Response::NotFound,
            Response::Conflict,
            Response::HostTicket("payload.tag".into()),
            Response::FoundRelay {
                addr: "10.0.0.2:47820".into(),
                relay_addr: "10.0.0.3:47822".into(),
                relay_tcp_addr: "10.0.0.3:443".into(),
                session_id: 9,
                ticket: "payload.tag".into(),
            },
            Response::ControlOk {
                public_addr: "203.0.113.5:60000".into(),
            },
            Response::FoundPunch {
                candidates: vec!["203.0.113.5:60000".into(), "10.0.0.2:47820".into()],
                relay_addr: "10.0.0.3:47822".into(),
                relay_tcp_addr: "10.0.0.3:443".into(),
                session_id: 9,
                ticket: "payload.tag".into(),
            },
            Response::PunchAccepted,
            Response::PunchUnavailable,
            Response::PunchNotify {
                client_addr: "198.51.100.7:50000".into(),
            },
        ] {
            let bytes = encode_response(&response);
            assert!(decode_response(&bytes).is_ok());
        }
    }

    #[test]
    fn server_lookup_roundtrip() {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "opendesk-id-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::at(&dir).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server = start_server(&store, "127.0.0.1", 0, Arc::clone(&stop), None).unwrap();
        let server_addr = server.local_addr;

        // 未注册时查询返回 None
        assert_eq!(lookup(&server_addr.to_string(), "123456789").unwrap(), None);

        // 用注册线程注册后可见
        let secret = "00".repeat(32);
        let registrar = spawn_registrar(
            server_addr.to_string(),
            "123456789".into(),
            secret,
            47820,
            Arc::clone(&stop),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut found = None;
        while Instant::now() < deadline {
            if let Ok(Some(addr)) = lookup(&server_addr.to_string(), "123456789") {
                found = Some(addr);
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
        assert_eq!(found.as_deref(), Some("127.0.0.1:47820"));

        stop.store(true, Ordering::SeqCst);
        let _ = registrar.join();
        server.join().unwrap();
    }

    #[test]
    fn relay_ticket_and_session_roundtrip() {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "opendesk-id-relay-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::at(&dir).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let secret = "00".repeat(32);
        let relay_secret = "11".repeat(32);
        let server = start_server(
            &store,
            "127.0.0.1",
            0,
            Arc::clone(&stop),
            Some(IdRelay {
                addr: "127.0.0.1:47822".into(),
                tcp_addr: "127.0.0.1:443".into(),
                secret: relay_secret.clone(),
            }),
        )
        .unwrap();
        let server_addr = server.local_addr.to_string();

        let registrar = spawn_registrar(
            server_addr.clone(),
            "123456789".into(),
            secret.clone(),
            47820,
            Arc::clone(&stop),
            None,
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if lookup(&server_addr, "123456789").unwrap().is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }

        let host_ticket = host_ticket(&server_addr, "123456789", &secret).unwrap();
        let verified =
            ticket::Ticket::verify(&host_ticket, &relay_secret, ROLE_HOST, None).unwrap();
        assert_eq!(verified.id, "123456789");

        set_relay_session(&server_addr, "123456789", &secret, 42).unwrap();
        let relay = lookup_relay(&server_addr, "123456789")
            .unwrap()
            .expect("应返回中继信息");
        assert_eq!(relay.relay_addr, "127.0.0.1:47822");
        assert_eq!(relay.session_id, 42);
        let verified =
            ticket::Ticket::verify(&relay.ticket, &relay_secret, ROLE_CLIENT, Some(42)).unwrap();
        assert_eq!(verified.id, "123456789");

        stop.store(true, Ordering::SeqCst);
        let _ = registrar.join();
        server.join().unwrap();
    }
}
