//! 线路协议 v2（M2 实现版）：TCP + 长度前缀 + 手写二进制编码。
//!
//! 设计稿原本规划 QUIC/TLS（见 `docs/protocol.md`），但当前构建环境无法获取
//! `quinn`/`rustls`/`postcard`，M2 先用 TCP 实现同一套会话语义：
//! - 帧格式：`u32` 小端长度 + 1 字节消息类型 + 负载；
//! - 认证：`Hello.token`，主机常量时间比较；
//! - 身份固定：TLS 证书指纹（TOFU），见 `transport` 与 `Welcome`；
//! - 帧：`FrameBegin` + 每条带一个 `Strip` + `FrameEnd`。
//!
//! 传输层被封装在 `write_message` / `read_message` 里，后续替换成 QUIC 时
//! 只需替换这两个函数与握手实现。

use std::io::{Read, Write};

use anyhow::{Context, Result, bail};

/// 协议版本：传输与编码方式变更时递增。v3 增加输入事件与延迟回执。
pub const PROTOCOL_VERSION: u16 = 5;
/// 默认 TCP 端口（与文档中的 QUIC 端口保持一致，便于后续切换）。
pub const DEFAULT_PORT: u16 = 47820;
/// 单条消息长度上限。
pub const MAX_MESSAGE: usize = 1024 * 1024;
/// 一条帧条纹的负载上限。
pub const MAX_STRIP: usize = 512 * 1024;

const CLIENT_HELLO: u8 = 1;
const CLIENT_PING: u8 = 2;
const CLIENT_BYE: u8 = 3;
const CLIENT_INPUT: u8 = 4;

const SERVER_WELCOME: u8 = 1;
const SERVER_FRAME_BEGIN: u8 = 2;
const SERVER_STRIP: u8 = 3;
const SERVER_FRAME_END: u8 = 4;
const SERVER_STATS: u8 = 5;
const SERVER_PONG: u8 = 6;
const SERVER_ERROR: u8 = 7;
const SERVER_AUDIO: u8 = 8;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

impl MouseButton {
    pub fn to_u8(self) -> u8 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 3,
            Self::Back => 4,
            Self::Forward => 5,
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Left),
            2 => Some(Self::Right),
            3 => Some(Self::Middle),
            4 => Some(Self::Back),
            5 => Some(Self::Forward),
            _ => None,
        }
    }
}

/// 跨平台按键枚举（物理键位）。数值写入协议，新增只能追加。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum Key {
    A = 1,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
    L,
    M,
    N,
    O,
    P,
    Q,
    R,
    S,
    T,
    U,
    V,
    W,
    X,
    Y,
    Z,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Escape,
    Tab,
    Backspace,
    Enter,
    Space,
    ShiftLeft,
    ShiftRight,
    ControlLeft,
    ControlRight,
    AltLeft,
    AltRight,
    MetaLeft,
    MetaRight,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    CapsLock,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Comma,
    Period,
    Slash,
    Backquote,
    PrintScreen,
    ScrollLock,
    Pause,
}

impl Key {
    pub fn to_u16(self) -> u16 {
        self as u16
    }

    pub fn from_u16(value: u16) -> Option<Self> {
        if (1..=Self::Pause as u16).contains(&value) {
            // SAFETY: 取值范围已校验，且枚举为 #[repr(u16)] 的连续值。
            Some(unsafe { std::mem::transmute::<u16, Self>(value) })
        } else {
            None
        }
    }
}

/// 客户端输入事件；坐标归一化到 `[0, 1]`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputEvent {
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseButton {
        button: MouseButton,
        pressed: bool,
        x: f32,
        y: f32,
    },
    Wheel {
        dx: f32,
        dy: f32,
    },
    Key {
        key: Key,
        pressed: bool,
    },
    ReleaseAll,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ClientMsg {
    Hello { version: u16, token: String },
    Ping { seq: u32 },
    Input { seq: u32, event: InputEvent },
    Bye { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    Welcome {
        version: u16,
        session_id: u64,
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
        /// 生成该帧前主机已应用的最新输入序号（用于客户端测量输入延迟）
        last_input_seq: u32,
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
    /// Opus 音频帧（20 ms，48 kHz 立体声）
    Audio {
        seq: u32,
        data: Vec<u8>,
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

    pub fn f32(&mut self, value: f32) -> &mut Self {
        self.u32(value.to_bits())
    }

    pub fn bool(&mut self, value: bool) -> &mut Self {
        self.u8(u8::from(value))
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

    pub fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }

    pub fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => bail!("非法布尔值 {other}"),
        }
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
        ClientMsg::Input { seq, event } => {
            let mut w = Writer::new(CLIENT_INPUT);
            w.u32(*seq);
            encode_input_event(&mut w, event);
            w.into_bytes()
        }
        ClientMsg::Bye { reason } => {
            let mut w = Writer::new(CLIENT_BYE);
            w.string(reason);
            w.into_bytes()
        }
    }
}

fn encode_input_event(w: &mut Writer, event: &InputEvent) {
    match event {
        InputEvent::MouseMove { x, y } => {
            w.u8(1).f32(*x).f32(*y);
        }
        InputEvent::MouseButton {
            button,
            pressed,
            x,
            y,
        } => {
            w.u8(2).u8(button.to_u8()).bool(*pressed).f32(*x).f32(*y);
        }
        InputEvent::Wheel { dx, dy } => {
            w.u8(3).f32(*dx).f32(*dy);
        }
        InputEvent::Key { key, pressed } => {
            w.u8(4).u16(key.to_u16()).bool(*pressed);
        }
        InputEvent::ReleaseAll => {
            w.u8(5);
        }
    }
}

fn decode_input_event(r: &mut Reader<'_>) -> Result<InputEvent> {
    let event = match r.u8()? {
        1 => InputEvent::MouseMove {
            x: r.f32()?,
            y: r.f32()?,
        },
        2 => InputEvent::MouseButton {
            button: MouseButton::from_u8(r.u8()?).context("未知鼠标按键")?,
            pressed: r.bool()?,
            x: r.f32()?,
            y: r.f32()?,
        },
        3 => InputEvent::Wheel {
            dx: r.f32()?,
            dy: r.f32()?,
        },
        4 => InputEvent::Key {
            key: Key::from_u16(r.u16()?).context("未知按键")?,
            pressed: r.bool()?,
        },
        5 => InputEvent::ReleaseAll,
        other => bail!("未知输入事件类型 {other}"),
    };
    Ok(event)
}

pub fn decode_client(data: &[u8]) -> Result<ClientMsg> {
    let mut r = Reader::new(data);
    let msg = match r.u8()? {
        CLIENT_HELLO => ClientMsg::Hello {
            version: r.u16()?,
            token: r.string(4096)?,
        },
        CLIENT_PING => ClientMsg::Ping { seq: r.u32()? },
        CLIENT_INPUT => ClientMsg::Input {
            seq: r.u32()?,
            event: decode_input_event(&mut r)?,
        },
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
            fps,
            strips,
            quality,
        } => {
            let mut w = Writer::new(SERVER_WELCOME);
            w.u16(*version)
                .u64(*session_id)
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
            last_input_seq,
        } => {
            let mut w = Writer::new(SERVER_FRAME_BEGIN);
            w.u32(*frame_id)
                .u32(*width)
                .u32(*height)
                .u16(*strips)
                .u64(*capture_ts_ms)
                .u16(*encode_ms)
                .u32(*last_input_seq);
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
        ServerMsg::Audio { seq, data } => {
            let mut w = Writer::new(SERVER_AUDIO);
            w.u32(*seq).bytes(data);
            w.into_bytes()
        }
    }
}

pub fn decode_server(data: &[u8]) -> Result<ServerMsg> {
    let mut r = Reader::new(data);
    let msg = match r.u8()? {
        SERVER_WELCOME => ServerMsg::Welcome {
            version: r.u16()?,
            session_id: r.u64()?,
            fps: r.u16()?,
            strips: r.u16()?,
            quality: r.u8()?,
        },
        SERVER_FRAME_BEGIN => ServerMsg::FrameBegin {
            frame_id: r.u32()?,
            width: r.u32()?,
            height: r.u32()?,
            strips: r.u16()?,
            capture_ts_ms: r.u64()?,
            encode_ms: r.u16()?,
            last_input_seq: r.u32()?,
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
        SERVER_AUDIO => ServerMsg::Audio {
            seq: r.u32()?,
            data: r.bytes(64 * 1024)?,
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
            ClientMsg::Input {
                seq: 9,
                event: InputEvent::MouseMove { x: 0.25, y: 0.75 },
            },
            ClientMsg::Input {
                seq: 10,
                event: InputEvent::Key {
                    key: Key::ControlLeft,
                    pressed: true,
                },
            },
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
        let messages = vec![
            ServerMsg::Welcome {
                version: PROTOCOL_VERSION,
                session_id: 42,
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
                last_input_seq: 8,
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
            ServerMsg::Audio {
                seq: 7,
                data: vec![1, 2, 3, 4],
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
    fn input_event_roundtrip_all_variants() {
        let events = [
            InputEvent::MouseMove { x: 0.1, y: 0.9 },
            InputEvent::MouseButton {
                button: MouseButton::Right,
                pressed: true,
                x: 0.5,
                y: 0.5,
            },
            InputEvent::Wheel { dx: -1.0, dy: 3.0 },
            InputEvent::Key {
                key: Key::F12,
                pressed: false,
            },
            InputEvent::ReleaseAll,
        ];
        for (seq, event) in events.into_iter().enumerate() {
            let msg = ClientMsg::Input {
                seq: seq as u32,
                event,
            };
            let bytes = encode_client(&msg);
            assert_eq!(decode_client(&bytes).unwrap(), msg);
        }
    }

    #[test]
    fn key_values_are_stable() {
        assert_eq!(Key::A.to_u16(), 1);
        assert_eq!(Key::Z.to_u16(), 26);
        assert_eq!(Key::Digit0.to_u16(), 27);
        assert_eq!(Key::F12.to_u16(), 48);
        assert_eq!(Key::Pause.to_u16(), 86);
        assert_eq!(Key::from_u16(86), Some(Key::Pause));
        assert_eq!(Key::from_u16(0), None);
        assert_eq!(Key::from_u16(999), None);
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
