//! 中继票据：由 ID 服务签发、中继服务校验的短期 HMAC 凭据。
//!
//! 票据只授予「连接中继」权限，不参与主机令牌认证；主机身份仍由证书指纹 TOFU 保证。

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::config::{constant_time_eq, hex_decode, hex_encode};
use crate::protocol::{Reader, Writer};

const VERSION: u8 = 1;
/// 主机申请中继会话。
pub const ROLE_HOST: u8 = 1;
/// 客户端连接中继会话。
pub const ROLE_CLIENT: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    pub id: String,
    pub role: u8,
    pub session_id: Option<u64>,
    pub expires_unix: u64,
    pub nonce: u64,
}

impl Ticket {
    pub fn new(id: &str, role: u8, session_id: Option<u64>, ttl_secs: u64) -> Self {
        Self {
            id: id.to_string(),
            role,
            session_id,
            expires_unix: now_unix() + ttl_secs,
            nonce: u64::from_le_bytes(
                crate::config::random_bytes(8)
                    .try_into()
                    .unwrap_or_default(),
            ),
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::new(VERSION);
        w.string(&self.id)
            .u8(self.role)
            .bool(self.session_id.is_some());
        if let Some(session_id) = self.session_id {
            w.u64(session_id);
        }
        w.u64(self.expires_unix).u64(self.nonce);
        w.into_bytes()
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let mut r = Reader::new(data);
        let version = r.u8()?;
        if version != VERSION {
            bail!("不支持的中继票据版本 {version}");
        }
        let id = r.string(64)?;
        let role = r.u8()?;
        let session_id = if r.bool()? { Some(r.u64()?) } else { None };
        let expires_unix = r.u64()?;
        let nonce = r.u64()?;
        r.finish()?;
        Ok(Self {
            id,
            role,
            session_id,
            expires_unix,
            nonce,
        })
    }

    /// 用中继 secret（64 位十六进制）签发票据，返回 `payload.tag` 十六进制串。
    pub fn sign(&self, secret_hex: &str) -> Result<String> {
        let payload = self.encode();
        let tag = hmac(secret_hex, &payload)?;
        Ok(format!("{}.{}", hex_encode(&payload), hex_encode(&tag)))
    }

    /// 校验票据签名、角色、会话与有效期。
    pub fn verify(
        token: &str,
        secret_hex: &str,
        expected_role: u8,
        expected_session: Option<u64>,
    ) -> Result<Self> {
        let (payload_hex, tag_hex) = token
            .split_once('.')
            .context("中继票据格式错误（缺少签名）")?;
        let payload = hex_decode(payload_hex).context("中继票据负载不是合法十六进制")?;
        let tag = hex_decode(tag_hex).context("中继票据签名不是合法十六进制")?;
        let expected = hmac(secret_hex, &payload)?;
        if !constant_time_eq(&tag, &expected) {
            bail!("中继票据签名无效");
        }
        let ticket = Self::decode(&payload)?;
        if ticket.role != expected_role {
            bail!("中继票据角色不匹配");
        }
        if ticket.session_id != expected_session {
            bail!("中继票据会话不匹配");
        }
        if now_unix() > ticket.expires_unix {
            bail!("中继票据已过期");
        }
        Ok(ticket)
    }
}

fn hmac(secret_hex: &str, payload: &[u8]) -> Result<Vec<u8>> {
    let key = hex_decode(secret_hex).context("中继 secret 不是合法十六进制")?;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&key).context("初始化 HMAC 失败")?;
    mac.update(payload);
    Ok(mac.finalize().into_bytes().to_vec())
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret() -> String {
        "11".repeat(32)
    }

    #[test]
    fn ticket_sign_verify_roundtrip() {
        let ticket = Ticket::new("123456789", ROLE_CLIENT, Some(42), 60);
        let token = ticket.sign(&secret()).unwrap();
        let verified = Ticket::verify(&token, &secret(), ROLE_CLIENT, Some(42)).unwrap();
        assert_eq!(verified.id, "123456789");
        assert_eq!(verified.session_id, Some(42));
    }

    #[test]
    fn ticket_rejects_tamper_role_session_and_expiry() {
        let ticket = Ticket::new("123456789", ROLE_HOST, None, 60);
        let token = ticket.sign(&secret()).unwrap();
        assert!(Ticket::verify(&token, &secret(), ROLE_CLIENT, None).is_err());

        let other = Ticket::new("123456789", ROLE_HOST, None, 60)
            .sign(&"22".repeat(32))
            .unwrap();
        assert!(Ticket::verify(&other, &secret(), ROLE_HOST, None).is_err());

        let mut expired = Ticket::new("123456789", ROLE_HOST, None, 60);
        expired.expires_unix = 1;
        let token = expired.sign(&secret()).unwrap();
        assert!(Ticket::verify(&token, &secret(), ROLE_HOST, None).is_err());

        assert!(
            Ticket::verify(&token, &secret(), ROLE_HOST, Some(7)).is_err(),
            "会话不匹配应拒绝"
        );
    }
}
