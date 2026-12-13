//! 会话传输抽象：直连使用 QUIC 流，中继使用「QUIC/TCP + 嵌套 TLS」。
//!
//! 主机/客户端的会话处理只依赖 [`SessionIo`] 的读写两端，不再直接依赖 `quinn` 流类型；
//! 这样同一条 `Hello/Welcome/Frame/Audio/Input` 逻辑可以跑在直连、QUIC 中继或 TCP 中继上。

use anyhow::Result;
use quinn::{RecvStream, SendStream};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

/// 可拆分的双工流（QUIC 双向流、TCP/TLS 流等）。
pub trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncReadWrite for T {}

/// 未拆分的双工流；中继控制消息与嵌套 TLS 都直接跑在它上面。
pub type Duplex = Box<dyn AsyncReadWrite>;

/// QUIC 双向流（读端 + 写端）组成的双工流。
pub type QuicDuplex = tokio::io::Join<RecvStream, SendStream>;
/// 中继路径上主机侧的嵌套 TLS 流。
pub type ServerTls = tokio_rustls::server::TlsStream<QuicDuplex>;
/// 中继路径上客户端侧的嵌套 TLS 流。
pub type ClientTls = tokio_rustls::client::TlsStream<QuicDuplex>;

/// 把 QUIC 的发送/接收流合成一个双工流。
pub fn quic_duplex(send: SendStream, recv: RecvStream) -> Duplex {
    Box::new(tokio::io::join(recv, send))
}

/// 会话的读写两端；读端可移动进读任务，写端留在写循环。
pub struct SessionIo {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
}

impl SessionIo {
    /// 直接使用 QUIC 双向流。
    pub fn from_quic(send: SendStream, recv: RecvStream) -> Self {
        Self::from_duplex(quic_duplex(send, recv))
    }

    /// 从任意双工流拆分读/写端。
    pub fn from_duplex<T: AsyncReadWrite + 'static>(stream: T) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader: Box::new(reader),
            writer: Box::new(writer),
        }
    }

    /// 中继路径：主机侧完成嵌套 TLS 后的流。
    pub fn from_server_tls<T: AsyncReadWrite + 'static>(
        tls: tokio_rustls::server::TlsStream<T>,
    ) -> Self {
        Self::from_duplex(tls)
    }

    /// 中继路径：客户端侧完成嵌套 TLS 后的流。
    pub fn from_client_tls<T: AsyncReadWrite + 'static>(
        tls: tokio_rustls::client::TlsStream<T>,
    ) -> Self {
        Self::from_duplex(tls)
    }

    /// 关闭写端（QUIC 发送 FIN / TLS close_notify）。
    pub async fn shutdown(&mut self) -> Result<()> {
        self.writer.shutdown().await?;
        Ok(())
    }
}
