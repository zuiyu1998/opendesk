//! opendesk 命令行入口。
//!
//! M1 用法：
//! ```text
//! opendesk [--test-pattern] [--display N] [--fps N] [--max-width N] [--quality N]
//!          [--headless SECONDS]
//! ```

use anyhow::{Result, bail};
use opendesk::{PipelineConfig, SourceKind, app, capture, pipeline};

struct Args {
    kind: SourceKind,
    config: PipelineConfig,
    headless: Option<f32>,
}

fn main() -> Result<()> {
    capture::init_process_dpi_awareness();
    let args = parse_args()?;
    if let Some(seconds) = args.headless {
        let ok = pipeline::run_headless(
            capture::open(args.kind, args.config.max_width)?,
            args.config,
            seconds,
        )?;
        if !ok {
            eprintln!(
                "M1 未达标：平均帧率低于 {:.0} fps（目标见 docs/mvp.md AC-2）",
                opendesk::MIN_FPS
            );
            std::process::exit(2);
        }
        return Ok(());
    }
    app::run(args.kind, args.config)
}

fn parse_args() -> Result<Args> {
    let mut kind = SourceKind::Display(0);
    let mut config = PipelineConfig::default();
    let mut headless = None;

    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--test-pattern" => kind = SourceKind::TestPattern,
            "--display" => kind = SourceKind::Display(parse_value(&mut iter, "--display")?),
            "--fps" => config.fps = parse_value(&mut iter, "--fps")?,
            "--max-width" => config.max_width = parse_value(&mut iter, "--max-width")?,
            "--quality" => config.jpeg_quality = parse_value(&mut iter, "--quality")?,
            "--strips" => config.strips = parse_value(&mut iter, "--strips")?,
            "--headless" => headless = Some(parse_value(&mut iter, "--headless")?),
            "--help" | "-h" => {
                print_help();
                std::process::exit(0);
            }
            other => bail!("未知参数 {other}；使用 --help 查看用法"),
        }
    }

    if config.fps <= 0.0 {
        bail!("--fps 必须大于 0");
    }
    if config.jpeg_quality == 0 || config.jpeg_quality > 100 {
        bail!("--quality 取值范围 1–100");
    }
    if config.strips == 0 || config.strips > 16 {
        bail!("--strips 取值范围 1–16");
    }
    Ok(Args {
        kind,
        config,
        headless,
    })
}

fn parse_value<T: std::str::FromStr>(
    iter: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    let raw = iter
        .next()
        .ok_or_else(|| anyhow::anyhow!("{flag} 缺少取值"))?;
    raw.parse::<T>()
        .map_err(|err| anyhow::anyhow!("{flag} 取值 {raw} 无法解析: {err}"))
}

fn print_help() {
    println!(
        "opendesk M1 本机画面回环\n\
         \n\
         用法: opendesk [选项]\n\
         \n\
         选项:\n\
           默认            抓取主显示器并打开预览窗口\n\
           --test-pattern  使用合成画面（无需屏幕，CI/远程环境可用）\n\
           --display N     显示器序号（M1 仅支持 0）\n\
           --fps N         目标帧率，默认 20\n\
           --max-width N   输出最大宽度，默认 1920\n\
           --quality N     JPEG 质量 1-100，默认 70\n\
           --strips N      横向条纹并行编码数，默认 4\n\
           --headless SECS 无窗口运行指定秒数并输出统计，帧率低于 18 fps 时退出码 2\n\
           -h, --help      显示本帮助\n\
         \n\
         窗口快捷键: F3 统计叠加 / F11 全屏"
    );
}
