//! opendesk 库入口：M1 本机画面回环（采集 → JPEG → 解码 → 纹理）。

pub mod app;
pub mod capture;
pub mod decode;
pub mod encode;
pub mod pipeline;

pub use capture::SourceKind;
pub use pipeline::PipelineConfig;

/// M1 校验目标：有持续变化时平均帧率不低于 18 fps（见 docs/mvp.md AC-2）。
pub const MIN_FPS: f32 = 18.0;
