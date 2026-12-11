//! 线路协议 v2（M2 实现版）：TCP + 长度前缀 + 手写二进制编码。
//!
//! 设计稿原本规划 QUIC/TLS（见 `docs/protocol.md`），但当前构建环境无法获取
//! `quinn`/`rustls`/`postcard`，M2 先用 TCP 实现同一套会话语义：
//! - 帧格式：`u32` 小端长度 + 1 字节消息类型 + 负载；
//! - 认证：`Hello.token`，主机常量时间比较；
//! - 身份固定：`Welcome.server_id`（32 字节随机身份），客户端 TOFU 固定；
//! - 帧：`FrameBegin` + 每条带一个 `Strip` + `FrameEnd`。
//!
//! 传输层被封装在 `write_message` / `read_message` 里，后续替换成 QUIC 时
//! 只需替换这两个函数与握手实现。

use std::io::{Read, Write};

use anyhow::{Context, Result, bail};

/// 协议版本：传输与编码方式变更时递增。
pub const PROTOCOL_VERSION: u16 = 2;
/// 默认 TCP 端口（与文档中的 QUIC 端口保持一致，便于后续切换）。
pub const DEFAULT_PORT: u16 = 47820;
/// 单条消息长度上限。
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// 一条帧条纹的负载上限。
pub const MAX_STRIP: usize = 512 * 1024;

const CLIENT_HELLO: u8 = 1;
const CLIENT_PING: u8 = 2;
const CLIENT_BYE: u8 = 3;

const SERVER_WELCOME: u8 = 1;
const SERVER_FRAME_BEGIN: u8 = 2;
const SERVER_STRIP: u8 = 3;
const SERVER_FRAME_END: u8 = 4;
const SERVER_STATS: u8 = 5;
const SERVER_PONG: u8 = 6;
const SERVER_ERROR: u8 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    Protocol = 1,
    Unauthorized = 2,
    VersionMismatch = 3,
    Busy = 4,
    ScreenUnavailable = 5,
    Timeout = 6,
    Internal = 7,
}

impl ErrorCode {
    fn from_u8(value: u8) -> Self {
        match value {
            2 => Self::Unauthorized,
            3 => Self::VersionMismatch,
            4 => Self::Busy,
            5 => Self::ScreenUnavailable,
            6 => Self::Timeout,
            7 => Self::Internal,
            _ => Self::Protocol,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMsg {
    Hello { version: u16, token: String },
    Ping { seq: u32 },
    Bye { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    Welcome {
        version: u16,
        session_id: u64,
        server_id: [u8; 32],
        fps: u16,
        strips: u16,
        quality: u8,
    },
    FrameBegin {
        frame_id: u32,
        width: u32,
        height: u32,
        strips: u16,
        capture_ts_ms: u64,
        encode_ms: u16,
    },
    Strip {
        frame_id: u32,
        index: u16,
        y: u32,
        height: u32,
        data: Vec<u8>,
    },
    FrameEnd {
        frame_id: u32,
    },
    Stats {
        fps: u16,
        encode_ms: u16,
        dropped: u32,
    },
    Pong {
        seq: u32,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

/// 简单字节写入器。
#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new(msg_type: u8) -> Self {
        let mut writer = Self::default();
        writer.buf.push(msg_type);
        writer
    }

    pub fn u8(&mut self, value: u8) -> &mut Self {
        self.buf.push(value);
        self
    }

    pub fn u16(&mut self, value: u16) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u32(&mut self, value: u32) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(&mut self, value: u64) -> &mut Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn bytes(&mut self, value: &[u8]) -> &mut Self {
        self.u32(value.len() as u32);
        self.buf.extend_from_slice(value);
        self
    }

    pub fn string(&mut self, value: &str) -> &mut Self {
        self.bytes(value.as_bytes())
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// 带边界检查的字节读取器。
pub struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn u8(&mut self) -> Result<u8> {
        let byte = *self.data.get(self.pos).context("协议数据提前结束（u8）")?;
        self.pos += 1;
        Ok(byte)
    }

    pub fn u16(&mut self) -> Result<u16> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    pub fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(arr))
    }

    pub fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(len).context("协议长度溢出")?;
        if end > self.data.len() {
            bail!("协议数据提前结束（需要 {len} 字节）");
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let len = self.u32()? as usize;
        if len > max {
            bail!("长度 {len} 超过上限 {max}");
        }
        Ok(self.take(len)?.to_vec())
    }

    pub fn string(&mut self, max: usize) -> Result<String> {
        let bytes = self.bytes(max)?;
        String::from_utf8(bytes).context("字符串不是合法 UTF-8")
    }

    pub fn finish(&self) -> Result<()> {
        if self.pos != self.data.len() {
            bail!("消息尾部有 {} 字节多余数据", self.data.len() - self.pos);
        }
        Ok(())
    }
}

pub fn encode_client(msg: &ClientMsg) -> Vec<u8> {
    match msg {
        ClientMsg::Hello { version, token } => {
            let mut w = Writer::new(CLIENT_HELLO);
            w.u16(*version).string(token);
            w.into_bytes()
        }
        ClientMsg::Ping { seq } => {
            let mut w = Writer::new(CLIENT_PING);
            w.u32(*seq);
            w.into_bytes()
        }
        ClientMsg::Bye { reason } => {
            let mut w = Writer::new(CLIENT_BYE);
            w.string(reason);
            w.into_bytes()
        }
    }
}

pub fn decode_client(data: &[u8]) -> Result<ClientMsg> {
    let mut r = Reader::new(data);
    let msg = match r.u8()? {
        CLIENT_HELLO => ClientMsg::Hello {
            version: r.u16()?,
            token: r.string(4096)?,
        },
        CLIENT_PING => ClientMsg::Ping { seq: r.u32()? },
        CLIENT_BYE => ClientMsg::Bye {
            reason: r.string(4096)?,
        },
        other => bail!("未知客户端消息类型 {other}"),
    };
    r.finish()?;
    Ok(msg)
}

pub fn encode_server(msg: &ServerMsg) -> Vec<u8> {
    match msg {
        ServerMsg::Welcome {
            version,
            session_id,
            server_id,
            fps,
            strips,
            quality,
        } => {
            let mut w = Writer::new(SERVER_WELCOME);
            w.u16(*version)
                .u64(*session_id)
                .bytes(server_id)
                .u16(*fps)
                .u16(*strips)
                .u8(*quality);
            w.into_bytes()
        }
        ServerMsg::FrameBegin {
            frame_id,
            width,
            height,
            strips,
            capture_ts_ms,
            encode_ms,
        } => {
            let mut w = Writer::new(SERVER_FRAME_BEGIN);
            w.u32(*frame_id)
                .u32(*width)
                .u32(*height)
                .u16(*strips)
                .u64(*capture_ts_ms)
                .u16(*encode_ms);
            w.into_bytes()
        }
        ServerMsg::Strip {
            frame_id,
            index,
            y,
            height,
            data,
        } => {
            let mut w = Writer::new(SERVER_STRIP);
            w.u32(*frame_id)
                .u16(*index)
                .u32(*y)
                .u32(*height)
                .bytes(data);
            w.into_bytes()
        }
        ServerMsg::FrameEnd { frame_id } => {
            let mut w = Writer::new(SERVER_FRAME_END);
            w.u32(*frame_id);
            w.into_bytes()
        }
        ServerMsg::Stats {
            fps,
            encode_ms,
            dropped,
        } => {
            let mut w = Writer::new(SERVER_STATS);
            w.u16(*fps).u16(*encode_ms).u32(*dropped);
            w.into_bytes()
        }
        ServerMsg::Pong { seq } => {
            let mut w = Writer::new(SERVER_PONG);
            w.u32(*seq);
            w.into_bytes()
        }
        ServerMsg::Error { code, message } => {
            let mut w = Writer::new(SERVER_ERROR);
            w.u8(*code as u8).string(message);
            w.into_bytes()
        }
    }
}

pub fn decode_server(data: &[u8]) -> Result<ServerMsg> {
    let mut r = Reader::new(data);
    let msg = match r.u8()? {
        SERVER_WELCOME => {
            let version = r.u16()?;
            let session_id = r.u64()?;
            let id_bytes = r.bytes(64)?;
            let server_id: [u8; 32] = id_bytes
                .try_into()
                .map_err(|_| anyhow::anyhow!("server_id 长度必须为 32"))?;
            ServerMsg::Welcome {
                version,
                session_id,
                server_id,
                fps: r.u16()?,
                strips: r.u16()?,
                quality: r.u8()?,
            }
        }
        SERVER_FRAME_BEGIN => ServerMsg::FrameBegin {
            frame_id: r.u32()?,
            width: r.u32()?,
            height: r.u32()?,
            strips: r.u16()?,
            capture_ts_ms: r.u64()?,
            encode_ms: r.u16()?,
        },
        SERVER_STRIP => ServerMsg::Strip {
            frame_id: r.u32()?,
            index: r.u16()?,
            y: r.u32()?,
            height: r.u32()?,
            data: r.bytes(MAX_STRIP)?,
        },
        SERVER_FRAME_END => ServerMsg::FrameEnd { frame_id: r.u32()? },
        SERVER_STATS => ServerMsg::Stats {
            fps: r.u16()?,
            encode_ms: r.u16()?,
            dropped: r.u32()?,
        },
        SERVER_PONG => ServerMsg::Pong { seq: r.u32()? },
        SERVER_ERROR => ServerMsg::Error {
            code: ErrorCode::from_u8(r.u8()?),
            message: r.string(4096)?,
        },
        other => bail!("未知服务端消息类型 {other}"),
    };
    r.finish()?;
    Ok(msg)
}

/// 写入一条长度前缀消息并 flush。
pub fn write_message(stream: &mut impl Write, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_MESSAGE {
        bail!("消息 {} 字节超过上限", payload.len());
    }
    let len = (payload.len() as u32).to_le_bytes();
    stream.write_all(&len).context("写入消息长度失败")?;
    stream.write_all(payload).context("写入消息负载失败")?;
    stream.flush().context("flush 失败")?;
    Ok(())
}

/// 读取一条长度前缀消息。
pub fn read_message(stream: &mut impl Read) -> Result<Vec<u8>> {
    let mut len_bytes = [0u8; 4];
    stream
        .read_exact(&mut len_bytes)
        .context("读取消息长度失败")?;
    let len = u32::from_le_bytes(len_bytes) as usize;
    if len == 0 || len > MAX_MESSAGE {
        bail!("非法消息长度 {len}");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).context("读取消息负载失败")?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_roundtrip() {
        for msg in [
            ClientMsg::Hello {
                version: PROTOCOL_VERSION,
                token: "deadbeef".into(),
            },
            ClientMsg::Ping { seq: 7 },
            ClientMsg::Bye {
                reason: "user quit".into(),
            },
        ] {
            let bytes = encode_client(&msg);
            assert_eq!(decode_client(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn server_roundtrip() {
        let id = [7u8; 32];
        let messages = vec![
            ServerMsg::Welcome {
                version: PROTOCOL_VERSION,
                session_id: 42,
                server_id: id,
                fps: 20,
                strips: 4,
                quality: 70,
            },
            ServerMsg::FrameBegin {
                frame_id: 3,
                width: 1920,
                height: 1200,
                strips: 4,
                capture_ts_ms: 1234,
                encode_ms: 12,
            },
            ServerMsg::Strip {
                frame_id: 3,
                index: 1,
                y: 300,
                height: 300,
                data: vec![1, 2, 3, 4],
            },
            ServerMsg::FrameEnd { frame_id: 3 },
            ServerMsg::Stats {
                fps: 20,
                encode_ms: 12,
                dropped: 0,
            },
            ServerMsg::Pong { seq: 9 },
            ServerMsg::Error {
                code: ErrorCode::Unauthorized,
                message: "bad token".into(),
            },
        ];
        for msg in messages {
            let bytes = encode_server(&msg);
            assert_eq!(decode_server(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn rejects_truncated_and_oversized() {
        let bytes = encode_server(&ServerMsg::Pong { seq: 1 });
        assert!(decode_server(&bytes[..bytes.len() - 1]).is_err());

        let mut writer = Writer::new(SERVER_STRIP);
        writer
            .u32(1)
            .u16(0)
            .u32(0)
            .u32(0)
            .u32((MAX_STRIP + 1) as u32);
        assert!(decode_server(&writer.into_bytes()).is_err());
    }

    #[test]
    fn framing_roundtrip() {
        let payload = encode_client(&ClientMsg::Ping { seq: 5 });
        let mut buf = Vec::new();
        write_message(&mut buf, &payload).unwrap();
        let decoded = read_message(&mut buf.as_slice()).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn rejects_zero_length() {
        let mut buf = Vec::new();
        buf.extend_from_slice(&0u32.to_le_bytes());
        assert!(read_message(&mut buf.as_slice()).is_err());
    }
}
