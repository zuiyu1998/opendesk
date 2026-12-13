//! opendesk 库入口。
//!
//! - M1：本机画面回环（采集 → 编码 → 解码 → Bevy 纹理）
//! - M2：QUIC/TLS 会话层（认证、TOFU、帧传输、自动重连）
//! - 0.0.1：GUI 启动器、按 ID 连接（`ids`）与音频（`audio`）

pub mod app;
pub mod audio;
pub mod capture;
pub mod client;
pub mod clipboard;
pub mod config;
pub mod decode;
pub mod encode;
pub mod host;
pub mod ids;
pub mod inject;
pub mod logging;
pub mod pipeline;
pub mod protocol;
pub mod relay;
pub mod service;
pub mod session;
pub mod ticket;
pub mod transport;

pub use capture::SourceKind;
pub use client::{ClientConfig, ClientEvent};
pub use host::{HostConfig, HostEvent, HostInfo};
pub use pipeline::PipelineConfig;

/// M1 校验目标：有持续变化时平均帧率不低于 18 fps（见 docs/mvp.md AC-2）。
pub const MIN_FPS: f32 = 18.0;
