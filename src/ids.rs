//! ID 客户端协议：把 6–12 位数字 ID 映射到主机地址，供客户端按 ID 连接。
//!
//! 本项目**不再内置本地 ID 服务端**（`opendesk id-server` 已移除）；这里保留客户端侧
//! 注册、查询、打洞控制与中继票据获取，可连接任意兼容 `opendesk-id/1` 的外部实现。
//! 协议复用 QUIC + TLS 1.3（ALPN `opendesk-id/1`），服务端证书不做固定：
//! ID 服务只承担「地址解析」，连接主机的安全仍由主机证书指纹 TOFU 保证。
//!
//! 三种客户端角色：
//! - [`spawn_registrar`]：主机后台上报 `ID -> 主机地址`；
//! - [`lookup`]：客户端把 ID 解析成 `ip:port`；
//! - [`open_control`]：主机保持控制连接，接收打洞通知。

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use quinn::{Endpoint, RecvStream, SendStream};

use crate::config::valid_instance_id;
use crate::protocol::{Reader, Writer};
use crate::transport;

/// ID 服务应用层 ALPN（与画面会话的 `opendesk/1` 区分）。
pub const ALPN: &[u8] = b"opendesk-id/1";
/// 默认 ID 服务端口。
pub const DEFAULT_PORT: u16 = 47821;
/// 注册租约与续约间隔。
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
    fn id_validation() {
        assert!(valid_instance_id("123456789"));
        assert!(!valid_instance_id("12345"));
        assert!(!valid_instance_id("12345678901a"));
        assert!(!valid_instance_id(""));
    }
}
