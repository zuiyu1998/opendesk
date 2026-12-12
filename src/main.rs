//! opendesk 命令行入口。
//!
//! 用法：
//! ```text
//! opendesk host [--bind ADDR] [--port N] [--test-pattern] ...
//! opendesk connect <HOST:PORT> [--token HEX] [--reset-pin] [--headless SECS]
//! opendesk [--test-pattern] ... [--headless SECS]     # M1 本机回环
//! ```

use anyhow::{Context, Result, bail};
use opendesk::config::{Config, Store};
use opendesk::{
    ClientConfig, PipelineConfig, SourceKind, app, capture, client, host, logging, pipeline,
};

fn main() -> Result<()> {
    capture::init_process_dpi_awareness();

    let store = Store::default_store()?;
    let (config, config_path) = Config::load(&store)?;
    let log_dir = config.log_dir(&store);
    let _guard = logging::init(&config.log.level, &log_dir)?;
    tracing::info!(config = %config_path.display(), log_dir = %log_dir.display(), "配置已加载");

    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("host") => run_host(args, &config),
        Some("connect") => run_connect(args, &config),
        Some("-h" | "--help") => {
            print_help();
            Ok(())
        }
        Some(flag) if flag.starts_with("--") => {
            let config = parse_local(flag.to_string(), args, &config)?;
            run_local(config)
        }
        Some(other) => bail!("未知子命令 {other}；使用 --help 查看用法"),
        None => {
            let config = parse_local(String::new(), args, &config)?;
            run_local(config)
        }
    }
}

struct LocalArgs {
    kind: SourceKind,
    pipeline: PipelineConfig,
    headless: Option<f32>,
}

fn run_local(args: LocalArgs) -> Result<()> {
    if let Some(seconds) = args.headless {
        let ok = pipeline::run_headless(
            capture::open(args.kind, args.pipeline.max_width)?,
            args.pipeline,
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
    app::run_local(args.kind, args.pipeline)
}

fn run_host(mut args: impl Iterator<Item = String>, config: &Config) -> Result<()> {
    let mut host_config = host::HostConfig {
        bind: config.host.bind.clone(),
        port: config.host.port,
        source: SourceKind::Display(config.host.display),
        pipeline: PipelineConfig {
            fps: config.host.fps,
            max_width: config.host.max_width,
            jpeg_quality: config.host.jpeg_quality,
            strips: config.host.strips,
        },
        require_auth: true,
        inject: true,
        token: None,
    };
    let mut no_auth = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => host_config.bind = next_value(&mut args, "--bind")?,
            "--port" => host_config.port = parse_value(&mut args, "--port")?,
            "--display" => {
                host_config.source = SourceKind::Display(parse_value(&mut args, "--display")?)
            }
            "--test-pattern" => host_config.source = SourceKind::TestPattern,
            "--fps" => host_config.pipeline.fps = parse_value(&mut args, "--fps")?,
            "--max-width" => {
                host_config.pipeline.max_width = parse_value(&mut args, "--max-width")?
            }
            "--quality" => host_config.pipeline.jpeg_quality = parse_value(&mut args, "--quality")?,
            "--strips" => host_config.pipeline.strips = parse_value(&mut args, "--strips")?,
            "--token" => host_config.token = Some(next_value(&mut args, "--token")?),
            "--no-auth" => no_auth = true,
            "-h" | "--help" => {
                print_host_help();
                return Ok(());
            }
            other => bail!("host 未知参数 {other}；使用 `opendesk host --help` 查看用法"),
        }
    }

    validate_pipeline(&host_config.pipeline)?;
    if no_auth {
        if !is_loopback(&host_config.bind) {
            bail!(
                "--no-auth 只允许绑定回环地址（当前 --bind {}）",
                host_config.bind
            );
        }
        host_config.require_auth = false;
        host_config.token = None;
    }
    host::run(host_config)
}

fn run_connect(mut args: impl Iterator<Item = String>, config: &Config) -> Result<()> {
    let mut addr = config.client.last_host.clone();
    let mut token = config.client.token.clone().unwrap_or_default();
    let mut reset_pin = false;
    let mut headless = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--token" => token = next_value(&mut args, "--token")?,
            "--reset-pin" => reset_pin = true,
            "--headless" => headless = Some(parse_value(&mut args, "--headless")?),
            "-h" | "--help" => {
                print_connect_help();
                return Ok(());
            }
            other if !other.starts_with('-') && addr.is_none() => {
                addr = Some(other.to_string());
            }
            other => bail!("connect 未知参数 {other}；使用 `opendesk connect --help` 查看用法"),
        }
    }

    let addr = addr.context("缺少主机地址，例如 `opendesk connect 192.168.1.20:47820`")?;
    let client_config = ClientConfig {
        addr,
        token,
        reset_pin,
    };
    match headless {
        Some(seconds) => client::run_headless(client_config, seconds),
        None => app::run_client(client_config),
    }
}

fn parse_local(
    first: String,
    mut args: impl Iterator<Item = String>,
    config: &Config,
) -> Result<LocalArgs> {
    let mut kind = SourceKind::Display(config.host.display);
    let mut pipeline = PipelineConfig {
        fps: config.host.fps,
        max_width: config.host.max_width,
        jpeg_quality: config.host.jpeg_quality,
        strips: config.host.strips,
    };
    let mut headless = None;

    let mut pending = if first.is_empty() { None } else { Some(first) };
    loop {
        let arg = match pending.take() {
            Some(arg) => arg,
            None => match args.next() {
                Some(arg) => arg,
                None => break,
            },
        };
        match arg.as_str() {
            "--test-pattern" => kind = SourceKind::TestPattern,
            "--display" => kind = SourceKind::Display(parse_value(&mut args, "--display")?),
            "--fps" => pipeline.fps = parse_value(&mut args, "--fps")?,
            "--max-width" => pipeline.max_width = parse_value(&mut args, "--max-width")?,
            "--quality" => pipeline.jpeg_quality = parse_value(&mut args, "--quality")?,
            "--strips" => pipeline.strips = parse_value(&mut args, "--strips")?,
            "--headless" => headless = Some(parse_value(&mut args, "--headless")?),
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            other => bail!("未知参数 {other}；使用 --help 查看用法"),
        }
    }

    validate_pipeline(&pipeline)?;
    Ok(LocalArgs {
        kind,
        pipeline,
        headless,
    })
}

fn validate_pipeline(config: &PipelineConfig) -> Result<()> {
    if config.fps <= 0.0 {
        bail!("--fps 必须大于 0");
    }
    if config.jpeg_quality == 0 || config.jpeg_quality > 100 {
        bail!("--quality 取值范围 1–100");
    }
    if config.strips == 0 || config.strips > 16 {
        bail!("--strips 取值范围 1–16");
    }
    Ok(())
}

fn next_value(iter: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    iter.next().with_context(|| format!("{flag} 缺少取值"))
}

fn parse_value<T: std::str::FromStr>(
    iter: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    let raw = next_value(iter, flag)?;
    raw.parse::<T>()
        .map_err(|err| anyhow::anyhow!("{flag} 取值 {raw} 无法解析: {err}"))
}

fn is_loopback(bind: &str) -> bool {
    matches!(bind, "127.0.0.1" | "::1" | "localhost")
}

fn print_help() {
    println!(
        "opendesk — Rust + Bevy 远程桌面（本机回环 / QUIC 远程客户端）\n\
         \n\
         用法:\n\
           opendesk host [选项]              启动主机（被控端）\n\
           opendesk connect <HOST:PORT>      连接主机并打开预览窗口\n\
           opendesk [选项]                   本机画面回环\n\
         \n\
         配置文件: %APPDATA%\\opendesk\\config.toml（OPENDESK_HOME 可覆盖目录）\n\
         日志: 数据目录下 logs/opendesk.log（按天滚动）\n\
         \n\
         M1 / 本机回环选项:\n\
           --test-pattern   使用合成画面\n\
           --display N      显示器序号（仅支持 0）\n\
           --fps N          目标帧率，默认 20\n\
           --max-width N    输出最大宽度，默认 1920\n\
           --quality N      JPEG 质量 1-100，默认 70\n\
           --strips N       条纹并行数 1-16，默认 4\n\
           --headless SECS  无窗口运行并输出统计，低于 18 fps 时退出码 2\n\
         \n\
         窗口快捷键: F3 统计叠加 / F11 全屏 / F12 断开 / R 重连\n\
         \n\
         子命令帮助: opendesk host --help / opendesk connect --help"
    );
}

fn print_host_help() {
    println!(
        "opendesk host — 启动主机（被控端），等待客户端连接\n\
         \n\
         用法: opendesk host [选项]\n\
         \n\
         选项:\n\
           --bind ADDR      监听地址，默认 0.0.0.0\n\
           --port PORT      监听端口，默认 47820\n\
           --test-pattern   使用合成画面（无屏幕环境）\n\
           --display N      显示器序号，默认 0\n\
           --fps N          目标帧率，默认 20\n\
           --max-width N    输出最大宽度，默认 1920\n\
           --quality N      JPEG 质量 1-100，默认 70\n\
           --strips N       条纹并行数 1-16，默认 4\n\
           --token HEX      使用指定配对令牌（默认读取数据目录 token 文件）\n\
           --no-auth        关闭认证（仅允许 --bind 回环地址）"
    );
}

fn print_connect_help() {
    println!(
        "opendesk connect — 连接主机并显示远程画面\n\
         \n\
         用法: opendesk connect <HOST:PORT> [选项]\n\
         \n\
         选项:\n\
           --token HEX      配对令牌（主机启动时打印；也可写在 config.toml 的 [client].token）\n\
           --reset-pin      主机证书指纹变化时重新固定（TOFU）\n\
           --headless SECS  无 GUI 压测模式：连接后运行指定秒数并输出帧率/延迟/内存统计\n\
         \n\
         快捷键: F3 统计叠加 / F11 全屏 / F12 断开 / R 重连"
    );
}
