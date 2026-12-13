//! 结构化日志：滚动文件 + stderr。
//!
//! 日志目录默认为数据目录下的 `logs/`，由 `config.toml` 的 `[log]` 覆盖。
//! 文件按天滚动，包含会话级字段（`session_id`、`peer`、错误码等）。

use std::path::Path;

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// 初始化全局 tracing；返回的 guard 必须在进程内保持存活。
pub fn init(level: &str, log_dir: &Path) -> Result<WorkerGuard> {
    std::fs::create_dir_all(log_dir)
        .with_context(|| format!("无法创建日志目录 {}", log_dir.display()))?;

    let file_appender = tracing_appender::rolling::daily(log_dir, "opendesk.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    // 中文 UI 由系统字体渲染；parley/icu4x 缺少 CJK 分词模型时会在每次排版打印
    // 「No segmentation model for complex script」错误。行宽已手工控制（NoWrap），
    // 该告警没有实际影响，这里只关闭该 target，避免刷屏。
    let directives = format!("{level},icu_segmenter=off,icu_provider=off");
    let filter = EnvFilter::try_new(&directives)
        .or_else(|_| EnvFilter::try_new("info,icu_segmenter=off,icu_provider=off"))
        .unwrap_or_else(|_| EnvFilter::new("info"));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(non_blocking)
        .with_ansi(false)
        .with_target(false);
    let stderr_layer = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false);

    tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer)
        .init();

    tracing::info!(log_dir = %log_dir.display(), "日志已初始化");
    Ok(guard)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_creates_log_dir() {
        let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
            "logs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // 注意：全局 subscriber 只能初始化一次，测试进程内可能已被其他测试初始化。
        let _ = init("info", &dir);
        assert!(dir.exists());
    }
}
