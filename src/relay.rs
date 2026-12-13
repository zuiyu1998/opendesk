//! 中继服务与中继控制协议。
//!
//! 主机主动向中继建立反向隧道（`AllocateHost`），客户端按 ID 服务返回的票据连接
//! （`ConnectClient`）；中继按 `session_id` 配对两条双工流，之后只转发字节。
//! 主机与客户端在配对流内再做一次 TLS 1.3（见 `session`），中继无法解密。
//!
//! 传输同时支持 QUIC/UDP（默认 47822）与 TCP/TLS（默认 47823，可部署为 443）；
//! 两者共用同一张会话表，因此主机走 QUIC、客户端走 TCP 也能配对。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use quinn::{Connection, Endpoint};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tracing::info;

use crate::config::{Store, random_bytes};
use crate::protocol::{Reader, Writer};
use crate::session::{self, Duplex};
use crate::ticket::{self, ROLE_CLIENT, ROLE_HOST};
use crate::transport;

/// 中继应用层 ALPN（QUIC 与 TCP 外层 TLS 共用）。
pub const ALPN: &[u8] = b"opendesk-relay/1";
/// 主机等待客户端的最长时间。
const HOST_WAIT: Duration = Duration::from_secs(120);
/// 中继双向拷贝缓冲。
const COPY_BUFFER: usize = 32 * 1024;

const REQ_ALLOCATE_HOST: u8 = 1;
const REQ_CONNECT_CLIENT: u8 = 2;

const RESP_ALLOCATED: u8 = 10;
const RESP_PAIRED: u8 = 11;
const RESP_ERROR: u8 = 12;

/// 根据 QUIC 中继地址与 TCP 端口推导 TCP 中继地址（同一主机）。
pub fn tcp_addr_for(server: &str, tcp_port: u16) -> String {
    match server.parse::<SocketAddr>() {
        Ok(addr) => SocketAddr::new(addr.ip(), tcp_port).to_string(),
        Err(_) => match server.rsplit_once(':') {
            Some((host, _)) => format!("{host}:{tcp_port}"),
            None => server.to_string(),
        },
    }
}

/// 主机 → 中继：申请一个中继会话。
pub fn encode_allocate_host(id: &str, ticket: &str) -> Vec<u8> {
    let mut w = Writer::new(REQ_ALLOCATE_HOST);
    w.string(id).string(ticket);
    w.into_bytes()
}

/// 客户端 → 中继：连接已分配的中继会话。
pub fn encode_connect_client(session_id: u64, ticket: &str) -> Vec<u8> {
    let mut w = Writer::new(REQ_CONNECT_CLIENT);
    w.u64(session_id).string(ticket);
    w.into_bytes()
}

/// 解析 `Allocated` 响应，返回会话 ID。
pub fn decode_allocated(data: &[u8]) -> Result<u64> {
    let mut r = Reader::new(data);
    let kind = r.u8()?;
    if kind == RESP_ERROR {
        bail!("中继错误: {}", r.string(512)?);
    }
    if kind != RESP_ALLOCATED {
        bail!("中继响应类型错误 {kind}");
    }
    let session_id = r.u64()?;
    r.finish()?;
    Ok(session_id)
}

/// 解析 `Paired` 响应。
pub fn decode_paired(data: &[u8]) -> Result<()> {
    let mut r = Reader::new(data);
    let kind = r.u8()?;
    if kind == RESP_ERROR {
        bail!("中继错误: {}", r.string(512)?);
    }
    if kind != RESP_PAIRED {
        bail!("中继响应类型错误 {kind}");
    }
    r.finish()?;
    Ok(())
}

enum Request {
    AllocateHost { id: String, ticket: String },
    ConnectClient { session_id: u64, ticket: String },
}

fn decode_request(data: &[u8]) -> Result<Request> {
    let mut r = Reader::new(data);
    let request = match r.u8()? {
        REQ_ALLOCATE_HOST => Request::AllocateHost {
            id: r.string(64)?,
            ticket: r.string(4096)?,
        },
        REQ_CONNECT_CLIENT => Request::ConnectClient {
            session_id: r.u64()?,
            ticket: r.string(4096)?,
        },
        other => bail!("未知中继请求类型 {other}"),
    };
    r.finish()?;
    Ok(request)
}

fn encode_allocated(session_id: u64) -> Vec<u8> {
    let mut w = Writer::new(RESP_ALLOCATED);
    w.u64(session_id);
    w.into_bytes()
}

fn encode_paired() -> Vec<u8> {
    Writer::new(RESP_PAIRED).into_bytes()
}

fn encode_error(message: &str) -> Vec<u8> {
    let mut w = Writer::new(RESP_ERROR);
    w.string(message);
    w.into_bytes()
}

struct PendingHost {
    id: String,
    stream: Duplex,
    created: std::time::Instant,
}

struct RelayState {
    sessions: Mutex<HashMap<u64, PendingHost>>,
    max_sessions: usize,
    max_bandwidth_mbps: u32,
    secret: String,
    active: AtomicU32,
    total: AtomicU64,
    bytes: AtomicU64,
}

struct SessionGuard {
    state: Arc<RelayState>,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.state.active.fetch_sub(1, Ordering::Relaxed);
    }
}

/// 中继运行指标。
#[derive(Debug, Clone, Copy, Default)]
pub struct RelayMetrics {
    pub active_sessions: u32,
    pub total_sessions: u64,
    pub bytes_forwarded: u64,
}

/// 已启动的中继服务。
pub struct RelayHandle {
    pub local_addr: SocketAddr,
    pub tcp_addr: SocketAddr,
    state: Arc<RelayState>,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<Result<()>>,
}

impl RelayHandle {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// 当前会话数、累计会话数与转发字节数。
    pub fn metrics(&self) -> RelayMetrics {
        RelayMetrics {
            active_sessions: self.state.active.load(Ordering::Relaxed),
            total_sessions: self.state.total.load(Ordering::Relaxed),
            bytes_forwarded: self.state.bytes.load(Ordering::Relaxed),
        }
    }

    pub fn join(self) -> Result<()> {
        match self.join.join() {
            Ok(result) => result,
            Err(_) => bail!("中继服务线程 panic"),
        }
    }
}

/// 启动中继服务（不阻塞）。
#[allow(clippy::too_many_arguments)]
pub fn start(
    store: &Store,
    bind: &str,
    port: u16,
    tcp_port: u16,
    secret: String,
    max_sessions: usize,
    max_bandwidth_mbps: u32,
    stop: Arc<AtomicBool>,
) -> Result<RelayHandle> {
    transport::install_crypto_provider();
    let cert = transport::load_or_create_cert(&store.dir().join("relay"))?;
    let server_config = transport::server_config_with_alpn(&cert, ALPN)?;
    let tls_acceptor = TlsAcceptor::from(Arc::new(transport::stream_server_config_with_alpn(
        &cert, ALPN,
    )?));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("创建中继运行时失败")?;
    let endpoint = {
        let _enter = runtime.enter();
        let addr: SocketAddr = crate::config::socket_addr(bind, port)?;
        Endpoint::server(server_config, addr).with_context(|| format!("无法监听 {addr}"))?
    };
    let local_addr = endpoint.local_addr().context("读取中继监听地址失败")?;

    let tcp_std = std::net::TcpListener::bind(crate::config::socket_addr(bind, tcp_port)?)
        .with_context(|| format!("无法监听中继 TCP {bind}:{tcp_port}"))?;
    tcp_std
        .set_nonblocking(true)
        .context("设置中继 TCP 非阻塞失败")?;
    let tcp_addr = tcp_std.local_addr().context("读取中继 TCP 地址失败")?;

    let state = Arc::new(RelayState {
        sessions: Mutex::new(HashMap::new()),
        max_sessions: max_sessions.max(1),
        max_bandwidth_mbps,
        secret,
        active: AtomicU32::new(0),
        total: AtomicU64::new(0),
        bytes: AtomicU64::new(0),
    });

    let stop_for_thread = Arc::clone(&stop);
    let state_for_thread = Arc::clone(&state);
    let join = thread::Builder::new()
        .name("opendesk-relay".into())
        .spawn(move || {
            runtime.block_on(async move {
                let tcp_listener =
                    TcpListener::from_std(tcp_std).context("注册中继 TCP 监听失败")?;
                let quic = serve_quic(
                    endpoint,
                    Arc::clone(&state_for_thread),
                    Arc::clone(&stop_for_thread),
                );
                let tcp = serve_tcp(
                    tcp_listener,
                    tls_acceptor,
                    Arc::clone(&state_for_thread),
                    Arc::clone(&stop_for_thread),
                );
                let _ = tokio::join!(quic, tcp);
                Ok(())
            })
        })
        .context("无法创建中继线程")?;

    Ok(RelayHandle {
        local_addr,
        tcp_addr,
        state,
        stop,
        join,
    })
}

/// 启动中继服务（阻塞，Ctrl+C 退出）。
#[allow(clippy::too_many_arguments)]
pub fn run(
    bind: String,
    port: u16,
    tcp_port: u16,
    secret: String,
    max_sessions: usize,
    max_bandwidth_mbps: u32,
) -> Result<()> {
    let store = Store::default_store()?;
    let stop = Arc::new(AtomicBool::new(false));
    let relay = start(
        &store,
        &bind,
        port,
        tcp_port,
        secret,
        max_sessions,
        max_bandwidth_mbps,
        stop,
    )?;
    println!(
        "opendesk relay 监听 QUIC {} / TCP {}（ALPN {}）",
        relay.local_addr,
        relay.tcp_addr,
        String::from_utf8_lossy(ALPN)
    );
    println!(
        "中继会话上限: {max_sessions}；每会话带宽: {}；secret 来自 relay.secret（ID 服务需一致）",
        if max_bandwidth_mbps == 0 {
            "不限".to_string()
        } else {
            format!("{max_bandwidth_mbps} Mbps")
        }
    );
    relay.join()
}

async fn serve_quic(
    endpoint: Endpoint,
    state: Arc<RelayState>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let shutdown = Arc::new(tokio::sync::Notify::new());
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
                let Some(incoming) = incoming else { break };
                let state = Arc::clone(&state);
                tokio::spawn(async move {
                    match incoming.await {
                        Ok(conn) => {
                            if let Err(err) = handle_quic(conn, state).await {
                                eprintln!("[relay] QUIC 连接处理失败: {err:#}");
                            }
                        }
                        Err(err) => eprintln!("[relay] QUIC 握手失败: {err}"),
                    }
                });
            }
            _ = shutdown.notified() => break,
        }
    }
    endpoint.close(0u32.into(), b"relay shutdown");
    Ok(())
}

async fn serve_tcp(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    state: Arc<RelayState>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let shutdown = Arc::new(tokio::sync::Notify::new());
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
            incoming = listener.accept() => {
                let (stream, peer) = match incoming {
                    Ok(pair) => pair,
                    Err(err) => {
                        eprintln!("[relay] TCP accept 失败: {err}");
                        continue;
                    }
                };
                let state = Arc::clone(&state);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    match acceptor.accept(stream).await {
                        Ok(tls) => {
                            let stream: Duplex = Box::new(tls);
                            if let Err(err) = handle_stream(stream, state).await {
                                eprintln!("[relay] TCP 连接处理失败 peer={peer}: {err:#}");
                            }
                        }
                        Err(err) => eprintln!("[relay] TCP TLS 握手失败 peer={peer}: {err}"),
                    }
                });
            }
            _ = shutdown.notified() => break,
        }
    }
    Ok(())
}

async fn handle_quic(conn: Connection, state: Arc<RelayState>) -> Result<()> {
    let (send, recv) = conn.accept_bi().await.context("接受中继双向流失败")?;
    let stream = session::quic_duplex(send, recv);
    handle_stream(stream, state).await
}

async fn handle_stream(mut stream: Duplex, state: Arc<RelayState>) -> Result<()> {
    let first = transport::read_message(&mut stream)
        .await
        .context("读取中继请求失败")?;
    match decode_request(&first)? {
        Request::AllocateHost { id, ticket } => {
            if let Err(err) = verify_host_ticket(&id, &ticket, &state.secret) {
                send_error(&mut stream, &format!("{err:#}")).await;
                return Ok(());
            }
            let full = {
                let sessions = state
                    .sessions
                    .lock()
                    .map_err(|_| anyhow::anyhow!("中继会话表锁损坏"))?;
                sessions.len() >= state.max_sessions
            };
            if full {
                send_error(&mut stream, "中继会话已满").await;
                return Ok(());
            }
            let session_id = loop {
                let candidate = u64::from_le_bytes(random_bytes(8).try_into().unwrap_or_default());
                if candidate != 0
                    && !state
                        .sessions
                        .lock()
                        .map_err(|_| anyhow::anyhow!("中继会话表锁损坏"))?
                        .contains_key(&candidate)
                {
                    break candidate;
                }
            };
            transport::write_message(&mut stream, &encode_allocated(session_id))
                .await
                .context("发送 Allocated 失败")?;
            {
                let mut sessions = state
                    .sessions
                    .lock()
                    .map_err(|_| anyhow::anyhow!("中继会话表锁损坏"))?;
                sessions.insert(
                    session_id,
                    PendingHost {
                        id,
                        stream,
                        created: std::time::Instant::now(),
                    },
                );
            }
            let state_for_timeout = Arc::clone(&state);
            tokio::spawn(async move {
                tokio::time::sleep(HOST_WAIT).await;
                let pending = state_for_timeout
                    .sessions
                    .lock()
                    .ok()
                    .and_then(|mut sessions| sessions.remove(&session_id));
                if let Some(pending) = pending {
                    drop(pending.stream);
                }
            });
            Ok(())
        }
        Request::ConnectClient { session_id, ticket } => {
            if let Err(err) =
                ticket::Ticket::verify(&ticket, &state.secret, ROLE_CLIENT, Some(session_id))
            {
                send_error(&mut stream, &format!("{err:#}")).await;
                return Ok(());
            }
            let pending = state
                .sessions
                .lock()
                .map_err(|_| anyhow::anyhow!("中继会话表锁损坏"))?
                .remove(&session_id);
            let Some(pending) = pending else {
                send_error(&mut stream, "中继会话不存在或已过期").await;
                return Ok(());
            };
            if pending.created.elapsed() > HOST_WAIT {
                send_error(&mut stream, "中继会话已过期").await;
                drop(pending.stream);
                return Ok(());
            }
            info!(
                id = %pending.id,
                session_id,
                "中继会话已配对"
            );
            transport::write_message(&mut stream, &encode_paired())
                .await
                .context("发送 Paired 给客户端失败")?;
            let mut host_stream = pending.stream;
            transport::write_message(&mut host_stream, &encode_paired())
                .await
                .context("发送 Paired 给主机失败")?;

            state.active.fetch_add(1, Ordering::Relaxed);
            state.total.fetch_add(1, Ordering::Relaxed);
            let guard = Arc::new(SessionGuard {
                state: Arc::clone(&state),
            });
            let limit = state.max_bandwidth_mbps as u64 * 1_000_000 / 8;
            let (host_r, host_w) = tokio::io::split(host_stream);
            let (client_r, client_w) = tokio::io::split(stream);
            let state_a = Arc::clone(&state);
            let guard_a = Arc::clone(&guard);
            tokio::spawn(async move {
                copy_limited(host_r, client_w, limit, state_a).await;
                drop(guard_a);
            });
            let state_b = Arc::clone(&state);
            tokio::spawn(async move {
                copy_limited(client_r, host_w, limit, state_b).await;
                drop(guard);
            });
            Ok(())
        }
    }
}

async fn send_error(stream: &mut Duplex, message: &str) {
    let _ = transport::write_message(stream, &encode_error(message)).await;
}

/// 校验 host 票据，并强制票据 ID 与 AllocateHost 的 ID 一致。
fn verify_host_ticket(id: &str, ticket_token: &str, secret: &str) -> Result<ticket::Ticket> {
    let host_ticket = ticket::Ticket::verify(ticket_token, secret, ROLE_HOST, None)?;
    if host_ticket.id != id {
        bail!("中继票据 ID 与 AllocateHost 不匹配");
    }
    Ok(host_ticket)
}

async fn copy_limited<R, W>(
    mut reader: R,
    mut writer: W,
    bytes_per_sec: u64,
    state: Arc<RelayState>,
) where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut buffer = vec![0u8; COPY_BUFFER];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if writer.write_all(&buffer[..read]).await.is_err() {
            break;
        }
        state.bytes.fetch_add(read as u64, Ordering::Relaxed);
        if bytes_per_sec > 0 {
            let seconds = read as f64 / bytes_per_sec as f64;
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_messages_roundtrip() {
        let allocate = encode_allocate_host("123456789", "payload.tag");
        assert!(decode_request(&allocate).is_ok());

        let connect = encode_connect_client(7, "payload.tag");
        assert!(decode_request(&connect).is_ok());

        assert_eq!(decode_allocated(&encode_allocated(42)).unwrap(), 42);
        assert!(decode_paired(&encode_paired()).is_ok());
        assert!(decode_paired(&encode_error("busy")).is_err());
    }

    #[test]
    fn tcp_addr_derivation() {
        assert_eq!(tcp_addr_for("1.2.3.4:47822", 443), "1.2.3.4:443");
        assert_eq!(
            tcp_addr_for("[2001:db8::1]:47822", 443),
            "[2001:db8::1]:443"
        );
    }

    #[test]
    fn host_ticket_is_bound_to_id() {
        let secret = "11".repeat(32);
        let ticket = ticket::Ticket::new("123456789", ROLE_HOST, None, 60)
            .sign(&secret)
            .unwrap();
        assert!(verify_host_ticket("123456789", &ticket, &secret).is_ok());
        assert!(verify_host_ticket("987654321", &ticket, &secret).is_err());
    }
}
