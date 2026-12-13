//! QUIC + TLS 1.3 传输层：自签证书、指纹校验、ALPN、消息分帧。
//!
#![allow(deprecated)] // rustls ring provider 因后量子算法告警被标记 deprecated
//!
//! 取代 M2 的明文 TCP：证书由主机首次运行时生成并持久化，客户端以
//! SHA-256 指纹做 TOFU 固定；所有消息仍使用 `src/protocol.rs` 的长度前缀编码。

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{ClientConfig, EndpointConfig, ServerConfig, TransportConfig, VarInt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// 应用层 ALPN。
pub const ALPN: &[u8] = b"opendesk/1";
/// 打洞探测 ALPN（只用于打开 NAT，不建立媒体会话）。
pub const PUNCH_ALPN: &[u8] = b"opendesk-punch/1";
/// TLS SNI 中使用的服务名（自签证书的 SAN）。
pub const SERVER_NAME: &str = "opendesk.local";
/// 空闲超时：与文档中的 15 s 保持一致。
pub const IDLE_TIMEOUT_MS: u32 = 15_000;

/// 安装进程级 rustls crypto provider（ring），重复调用安全。
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn transport_config() -> TransportConfig {
    let mut config = TransportConfig::default();
    config.max_idle_timeout(Some(VarInt::from_u32(IDLE_TIMEOUT_MS).into()));
    config.keep_alive_interval(Some(Duration::from_secs(5)));
    config
}

/// 主机证书材料（DER 与指纹）。
#[derive(Clone)]
pub struct CertMaterial {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
    pub fingerprint: [u8; 32],
}

/// 计算证书 DER 的 SHA-256 指纹。
pub fn fingerprint_of(cert_der: &[u8]) -> [u8; 32] {
    let digest = Sha256::digest(cert_der);
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// 读取或生成自签证书（`cert.der` / `key.der`）。
pub fn load_or_create_cert(dir: &Path) -> Result<CertMaterial> {
    std::fs::create_dir_all(dir).with_context(|| format!("无法创建证书目录 {}", dir.display()))?;
    let cert_path = dir.join("cert.der");
    let key_path = dir.join("key.der");

    if let (Ok(cert_der), Ok(key_der)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
        return Ok(CertMaterial {
            fingerprint: fingerprint_of(&cert_der),
            cert_der,
            key_der,
        });
    }

    let certified = rcgen::generate_simple_self_signed(vec![SERVER_NAME.to_string()])
        .context("生成自签证书失败")?;
    let cert_der = certified.cert.der().to_vec();
    let key_der = certified.signing_key.serialize_der();
    std::fs::write(&cert_path, &cert_der).context("写入 cert.der 失败")?;
    std::fs::write(&key_path, &key_der).context("写入 key.der 失败")?;

    Ok(CertMaterial {
        fingerprint: fingerprint_of(&cert_der),
        cert_der,
        key_der,
    })
}

/// 构造 QUIC 服务端配置。
pub fn server_config(cert: &CertMaterial) -> Result<ServerConfig> {
    server_config_with_alpn(cert, ALPN)
}

/// 构造指定 ALPN 的 QUIC 服务端配置（ID 服务使用独立 ALPN）。
pub fn server_config_with_alpn(cert: &CertMaterial, alpn: &[u8]) -> Result<ServerConfig> {
    let tls = tls_server_config(cert, alpn)?;
    let quic_tls = QuicServerConfig::try_from(tls).context("构造 QUIC 服务端 TLS 失败")?;
    let mut server = ServerConfig::with_crypto(Arc::new(quic_tls));
    server.transport_config(Arc::new(transport_config()));
    Ok(server)
}

/// 构造用于「流式嵌套 TLS」的服务端配置（中继路径使用）。
pub fn stream_server_config(cert: &CertMaterial) -> Result<rustls::ServerConfig> {
    stream_server_config_with_alpn(cert, ALPN)
}

/// 构造指定 ALPN 的流式 TLS 服务端配置（中继 TCP 外层 TLS 使用）。
pub fn stream_server_config_with_alpn(
    cert: &CertMaterial,
    alpn: &[u8],
) -> Result<rustls::ServerConfig> {
    tls_server_config(cert, alpn)
}

fn tls_server_config(cert: &CertMaterial, alpn: &[u8]) -> Result<rustls::ServerConfig> {
    let certs = vec![CertificateDer::from(cert.cert_der.clone())];
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_der.clone()));
    let mut tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .context("构造 rustls 服务端配置失败")?;
    tls.alpn_protocols = vec![alpn.to_vec()];
    Ok(tls)
}

/// 记录对端证书指纹的校验器（应用层再做 TOFU 比对）。
struct FingerprintVerifier {
    provider: Arc<rustls::crypto::CryptoProvider>,
    observed: Arc<Mutex<Option<[u8; 32]>>>,
}

impl std::fmt::Debug for FingerprintVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FingerprintVerifier")
    }
}

impl ServerCertVerifier for FingerprintVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let mut observed = self
            .observed
            .lock()
            .map_err(|_| rustls::Error::General("fingerprint lock poisoned".into()))?;
        *observed = Some(fingerprint_of(end_entity.as_ref()));
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// 客户端观察到的服务端证书指纹（TOFU 校验前由校验器写入）。
pub type ObservedFingerprint = Arc<Mutex<Option<[u8; 32]>>>;

/// 构造 QUIC 客户端配置，并返回用于读取服务端证书指纹的槽位。
pub fn client_config() -> Result<(ClientConfig, ObservedFingerprint)> {
    client_config_with_alpn(ALPN)
}

/// 构造指定 ALPN 的 QUIC 客户端配置（ID 服务使用独立 ALPN）。
pub fn client_config_with_alpn(alpn: &[u8]) -> Result<(ClientConfig, ObservedFingerprint)> {
    let (tls, observed) = client_tls_config(alpn)?;
    let quic_tls = QuicClientConfig::try_from(tls).context("构造 QUIC 客户端 TLS 失败")?;
    let mut config = ClientConfig::new(Arc::new(quic_tls));
    config.transport_config(Arc::new(transport_config()));
    Ok((config, observed))
}

/// 构造用于「流式嵌套 TLS」的客户端配置（中继路径使用）。
pub fn stream_client_config() -> Result<(rustls::ClientConfig, ObservedFingerprint)> {
    client_tls_config(ALPN)
}

/// 构造指定 ALPN 的流式 TLS 客户端配置（中继 TCP 外层 TLS 使用）。
pub fn stream_client_config_with_alpn(
    alpn: &[u8],
) -> Result<(rustls::ClientConfig, ObservedFingerprint)> {
    client_tls_config(alpn)
}

fn client_tls_config(alpn: &[u8]) -> Result<(rustls::ClientConfig, ObservedFingerprint)> {
    let observed: ObservedFingerprint = Arc::new(Mutex::new(None));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .context("初始化 TLS 协议版本失败")?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(FingerprintVerifier {
            provider,
            observed: Arc::clone(&observed),
        }))
        .with_no_client_auth();
    tls.alpn_protocols = vec![alpn.to_vec()];
    Ok((tls, observed))
}

/// 创建客户端 Endpoint（绑定随机本地 UDP 端口）。
pub fn client_endpoint() -> Result<quinn::Endpoint> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").context("绑定客户端 UDP 端口失败")?;
    quinn::Endpoint::new(
        EndpointConfig::default(),
        None,
        socket,
        quinn::default_runtime().context("缺少 async runtime")?,
    )
    .context("创建 QUIC 客户端 Endpoint 失败")
}

/// 写入一条长度前缀消息（可用于 QUIC 流或嵌套 TLS 流）。
pub async fn write_message<W: AsyncWrite + Unpin>(send: &mut W, payload: &[u8]) -> Result<()> {
    if payload.len() > crate::protocol::MAX_MESSAGE {
        anyhow::bail!("消息 {} 字节超过上限", payload.len());
    }
    send.write_all(&(payload.len() as u32).to_le_bytes())
        .await
        .context("写入消息长度失败")?;
    send.write_all(payload).await.context("写入消息负载失败")?;
    Ok(())
}

/// 读取一条长度前缀消息（可用于 QUIC 流或嵌套 TLS 流）；对端关闭时返回错误。
pub async fn read_message<R: AsyncRead + Unpin>(recv: &mut R) -> Result<Vec<u8>> {
    let mut len_bytes = [0u8; 4];
    recv.read_exact(&mut len_bytes)
        .await
        .map_err(|err| anyhow::anyhow!("读取消息长度失败: {err}"))?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > crate::protocol::MAX_MESSAGE {
        anyhow::bail!("非法消息长度 {len}");
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .map_err(|err| anyhow::anyhow!("读取消息负载失败: {err}"))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_is_stable_and_sized() {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "opendesk-cert-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cert = load_or_create_cert(&dir).unwrap();
        assert_eq!(cert.fingerprint, fingerprint_of(&cert.cert_der));
        assert!(!cert.cert_der.is_empty());
        assert!(!cert.key_der.is_empty());

        // 再次加载应得到同一证书与指纹
        let again = load_or_create_cert(&dir).unwrap();
        assert_eq!(again.fingerprint, cert.fingerprint);
        assert_eq!(again.cert_der, cert.cert_der);
    }
}
