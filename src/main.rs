//! opendesk 命令行入口。
//!
//! CLI 使用 `clap` derive 定义；无子命令时启动 GUI，`local`/顶层本机参数用于回环测试。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use opendesk::config::{Config, Store, valid_instance_id};
use opendesk::{
    ClientConfig, HostConfig, PipelineConfig, SourceKind, app, capture, client, host, logging,
    pipeline, relay, service,
};

#[derive(Parser, Debug)]
#[command(
    name = "opendesk",
    version,
    about = "Rust + Bevy 远程桌面（GUI / 主机 / 客户端 / 中继 / 服务化）",
    long_about = None
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// 无子命令时的本机回环参数；不指定任何参数则启动 GUI。
    #[command(flatten)]
    local: LocalCli,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// 启动主机（被控端）
    Host(HostArgs),
    /// 连接主机（按 ID 或 ip:port）
    Connect(ConnectArgs),
    /// 启动中继服务
    Relay(RelayArgs),
    /// Windows 服务化（安装/启动/停止/状态/SAS）
    Service(ServiceArgs),
    /// 由服务在用户会话中拉起的 agent
    Agent(AgentArgs),
    /// 本机画面回环（M1 验证）
    Local(LocalCli),
}

#[derive(Args, Debug, Default)]
struct PipelineArgs {
    /// 使用合成画面
    #[arg(long)]
    test_pattern: bool,
    /// 显示器序号
    #[arg(long, value_name = "N")]
    display: Option<u32>,
    /// 目标帧率
    #[arg(long, value_name = "FPS")]
    fps: Option<f32>,
    /// 输出最大宽度
    #[arg(long = "max-width", value_name = "PX")]
    max_width: Option<u32>,
    /// JPEG 质量 1–100
    #[arg(long, value_name = "N")]
    quality: Option<u8>,
    /// JPEG 条纹并行数 1–16
    #[arg(long, value_name = "N")]
    strips: Option<usize>,
}

#[derive(Args, Debug, Default)]
struct LocalCli {
    #[command(flatten)]
    pipeline: PipelineArgs,
    /// 无 GUI 运行指定秒数（压测）
    #[arg(long, value_name = "SECS")]
    headless: Option<f32>,
}

impl LocalCli {
    fn is_empty(&self) -> bool {
        !self.pipeline.test_pattern
            && self.pipeline.display.is_none()
            && self.pipeline.fps.is_none()
            && self.pipeline.max_width.is_none()
            && self.pipeline.quality.is_none()
            && self.pipeline.strips.is_none()
            && self.headless.is_none()
    }
}

#[derive(Args, Debug)]
struct HostArgs {
    /// 监听地址
    #[arg(long, value_name = "ADDR")]
    bind: Option<String>,
    /// 监听端口
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,
    /// 使用指定配对令牌
    #[arg(long, value_name = "HEX")]
    token: Option<String>,
    /// 6–12 位数字连接 ID
    #[arg(long, value_name = "ID", value_parser = parse_instance_id)]
    id: Option<String>,
    /// ID 服务地址
    #[arg(long = "id-server", value_name = "ADDR")]
    id_server: Option<String>,
    /// 不注册 ID
    #[arg(long = "no-id")]
    no_id: bool,
    /// 中继地址（QUIC）
    #[arg(long, value_name = "ADDR")]
    relay: Option<String>,
    /// 中继 TCP/TLS 地址
    #[arg(long = "relay-tcp", value_name = "ADDR")]
    relay_tcp: Option<String>,
    /// 关闭中继
    #[arg(long = "no-relay")]
    no_relay: bool,
    /// 关闭系统音频采集
    #[arg(long = "no-audio")]
    no_audio: bool,
    /// Opus 码率（kbps，16–256）
    #[arg(long = "audio-bitrate", value_name = "KBPS")]
    audio_bitrate: Option<u32>,
    /// 关闭认证（仅限回环地址）
    #[arg(long = "no-auth")]
    no_auth: bool,
    #[command(flatten)]
    pipeline: PipelineArgs,
}

#[derive(Args, Debug)]
struct ConnectArgs {
    /// 目标 ID 或 ip:port
    #[arg(value_name = "ID|HOST:PORT", conflicts_with = "id")]
    addr: Option<String>,
    /// 以 --id 指定连接目标
    #[arg(long, value_name = "ID", value_parser = parse_instance_id)]
    id: Option<String>,
    /// 配对令牌
    #[arg(long, value_name = "HEX")]
    token: Option<String>,
    /// 忽略并重新固定证书指纹
    #[arg(long = "reset-pin")]
    reset_pin: bool,
    /// 无 GUI 运行指定秒数
    #[arg(long, value_name = "SECS")]
    headless: Option<f32>,
    /// ID 服务地址
    #[arg(long = "id-server", value_name = "ADDR")]
    id_server: Option<String>,
    /// 强制走中继（需要按 ID 连接）
    #[arg(long)]
    relay: bool,
    /// 关闭中继
    #[arg(long = "no-relay")]
    no_relay: bool,
    /// 跳过直连/打洞
    #[arg(long = "no-direct")]
    no_direct: bool,
    /// 强制优先直连
    #[arg(long)]
    direct: bool,
    /// 关闭客户端音频
    #[arg(long = "no-audio")]
    no_audio: bool,
    /// 强制开启客户端音频（含无头模式）
    #[arg(long)]
    audio: bool,
}

#[derive(Args, Debug)]
struct RelayArgs {
    /// 监听地址
    #[arg(long, value_name = "ADDR")]
    bind: Option<String>,
    /// QUIC 监听端口
    #[arg(long, value_name = "PORT")]
    port: Option<u16>,
    /// TCP/TLS 回退端口
    #[arg(long = "tcp-port", value_name = "PORT")]
    tcp_port: Option<u16>,
    /// 最大并发中继会话
    #[arg(long = "max-sessions", value_name = "N")]
    max_sessions: Option<usize>,
    /// 每会话带宽上限（Mbps，0=不限）
    #[arg(long = "max-bandwidth-mbps", value_name = "N")]
    max_bandwidth_mbps: Option<u32>,
}

#[derive(Args, Debug)]
struct ServiceArgs {
    #[command(subcommand)]
    command: ServiceCommand,
}

#[derive(Subcommand, Debug)]
enum ServiceCommand {
    /// 安装服务
    Install,
    /// 卸载服务
    Uninstall,
    /// 启动服务
    Start,
    /// 停止服务
    Stop,
    /// 查询状态
    Status,
    /// 本地触发 Ctrl+Alt+Del（SendSAS）
    Sas,
    /// 由 SCM 调用的服务入口
    Run,
}

#[derive(Args, Debug)]
struct AgentArgs {
    /// 服务创建的命名管道
    #[arg(long, value_name = "PIPE")]
    pipe: String,
    /// agent 数据目录
    #[arg(long = "data-dir", value_name = "DIR")]
    data_dir: Option<PathBuf>,
}

fn main() -> Result<()> {
    capture::init_process_dpi_awareness();

    let cli = Cli::parse();
    // service/agent 自己按服务/用户数据目录初始化日志；主入口不要抢先设置全局 subscriber。
    let internal = matches!(
        &cli.command,
        Some(Command::Service(_)) | Some(Command::Agent(_))
    );

    let store = Store::default_store()?;
    let (config, config_path) = Config::load(&store)?;
    let log_dir = config.log_dir(&store);
    let _guard = if internal {
        None
    } else {
        Some(logging::init(&config.log.level, &log_dir)?)
    };
    tracing::info!(config = %config_path.display(), log_dir = %log_dir.display(), "配置已加载");

    match cli.command {
        Some(Command::Host(args)) => run_host(args, &config),
        Some(Command::Connect(args)) => run_connect(args, &config),
        Some(Command::Relay(args)) => run_relay(args, &config, &store),
        Some(Command::Service(args)) => run_service_command(args),
        Some(Command::Agent(args)) => run_agent_command(args),
        Some(Command::Local(args)) => run_local(args, &config),
        None if cli.local.is_empty() => run_launcher(&config, &store),
        None => run_local(cli.local, &config),
    }
}

fn parse_instance_id(raw: &str) -> Result<String, String> {
    if valid_instance_id(raw) {
        Ok(raw.to_string())
    } else {
        Err("ID 必须是 6–12 位数字".to_string())
    }
}

/// 无参数启动：图形启动器（主机共享 + 连接远程）。
fn run_launcher(config: &Config, store: &Store) -> Result<()> {
    let token = store.token()?;
    let id = store.instance_id()?;
    let audio = config.audio.enabled;
    let id_server = if config.id.enabled {
        config.id.server.clone()
    } else {
        String::new()
    };

    let host = HostConfig {
        bind: config.host.bind.clone(),
        port: config.host.port,
        source: SourceKind::Display(config.host.display),
        pipeline: pipeline_defaults(config),
        require_auth: true,
        inject: true,
        token: Some(token.clone()),
        audio,
        audio_enabled: None,
        audio_bitrate_kbps: config.audio.bitrate_kbps,
        id: Some(id.clone()),
        id_server: if id_server.is_empty() {
            None
        } else {
            Some(id_server.clone())
        },
        relay: if config.relay.enabled {
            Some(config.relay.server.clone())
        } else {
            None
        },
        relay_tcp: if config.relay.enabled {
            Some(relay::tcp_addr_for(
                &config.relay.server,
                config.relay.tcp_port,
            ))
        } else {
            None
        },
        events: None,
        stop: None,
        sas_tx: None,
    };
    let client = ClientConfig {
        addr: config.client.last_host.clone().unwrap_or_default(),
        token: config.client.token.clone().unwrap_or_default(),
        reset_pin: false,
        audio,
        audio_enabled: None,
        relay: false,
        prefer_direct: config.connection.prefer_direct,
        direct_timeout_ms: config.connection.direct_timeout_ms,
        relay_timeout_ms: config.connection.relay_timeout_ms,
        id_server: id_server.clone(),
    };

    app::run_launcher(app::LauncherOptions {
        id,
        token,
        id_server,
        audio,
        host,
        client,
    })
}

struct LocalArgs {
    kind: SourceKind,
    pipeline: PipelineConfig,
    headless: Option<f32>,
}

fn run_local_mode(args: LocalArgs) -> Result<()> {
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

fn apply_pipeline(args: &PipelineArgs, source: &mut SourceKind, pipeline: &mut PipelineConfig) {
    if args.test_pattern {
        *source = SourceKind::TestPattern;
    } else if let Some(display) = args.display {
        *source = SourceKind::Display(display);
    }
    if let Some(fps) = args.fps {
        pipeline.fps = fps;
    }
    if let Some(max_width) = args.max_width {
        pipeline.max_width = max_width;
    }
    if let Some(quality) = args.quality {
        pipeline.jpeg_quality = quality;
    }
    if let Some(strips) = args.strips {
        pipeline.strips = strips;
    }
}

fn run_host(args: HostArgs, config: &Config) -> Result<()> {
    let mut source = SourceKind::Display(config.host.display);
    let mut pipeline = pipeline_defaults(config);
    apply_pipeline(&args.pipeline, &mut source, &mut pipeline);
    validate_pipeline(&pipeline)?;

    let mut host_config = HostConfig {
        bind: args.bind.unwrap_or_else(|| config.host.bind.clone()),
        port: args.port.unwrap_or(config.host.port),
        source,
        pipeline,
        require_auth: true,
        inject: true,
        token: args.token,
        audio: config.audio.enabled && !args.no_audio,
        audio_enabled: None,
        audio_bitrate_kbps: args.audio_bitrate.unwrap_or(config.audio.bitrate_kbps),
        id: args.id,
        id_server: if config.id.enabled {
            Some(config.id.server.clone())
        } else {
            None
        },
        relay: if config.relay.enabled {
            Some(config.relay.server.clone())
        } else {
            None
        },
        relay_tcp: if config.relay.enabled {
            Some(relay::tcp_addr_for(
                &config.relay.server,
                config.relay.tcp_port,
            ))
        } else {
            None
        },
        events: None,
        stop: None,
        sas_tx: None,
    };

    if let Some(id_server) = args.id_server {
        host_config.id_server = Some(id_server);
    }
    if args.no_id {
        host_config.id_server = None;
    }
    if let Some(relay_addr) = args.relay {
        host_config.relay = Some(relay_addr);
    }
    if let Some(relay_tcp) = args.relay_tcp {
        host_config.relay_tcp = Some(relay_tcp);
    }
    if args.no_relay {
        host_config.relay = None;
        host_config.relay_tcp = None;
    }
    if let Some(relay_addr) = &host_config.relay
        && host_config.relay_tcp.is_none()
    {
        host_config.relay_tcp = Some(relay::tcp_addr_for(relay_addr, config.relay.tcp_port));
    }

    if args.no_auth {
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

fn run_connect(args: ConnectArgs, config: &Config) -> Result<()> {
    let configured_addr = config.client.last_host.clone();
    let id_server = args.id_server.unwrap_or_else(|| {
        if config.id.enabled {
            config.id.server.clone()
        } else {
            String::new()
        }
    });
    let token = args
        .token
        .unwrap_or_else(|| config.client.token.clone().unwrap_or_default());
    let relay = args.relay && !args.no_relay;
    let prefer_direct = if args.direct {
        true
    } else if args.no_direct {
        false
    } else {
        config.connection.prefer_direct
    };
    let force_audio = args.audio;
    let audio = if args.audio {
        true
    } else if args.no_audio {
        false
    } else {
        config.audio.enabled
    };
    let headless = args.headless;

    // 优先级：--id > 位置参数 > 配置里的 [client].last_host
    let addr = args.id.or(args.addr).or(configured_addr).context(
        "缺少连接目标：`opendesk connect <ID>` 或 `opendesk connect 192.168.1.20:47820`",
    )?;
    if valid_instance_id(&addr) && id_server.is_empty() {
        bail!("按 ID {addr} 连接需要 ID 服务地址；请在配置 [id].server 或 --id-server 中指定");
    }
    if relay && !valid_instance_id(&addr) {
        bail!("--relay 需要按 ID 连接（6–12 位数字），当前目标 {addr} 是地址");
    }
    let client_config = ClientConfig {
        addr,
        token,
        reset_pin: args.reset_pin,
        // 无头模式默认不打开扬声器；显式 --audio 时用于验证音频链路
        audio: audio && (headless.is_none() || force_audio),
        audio_enabled: None,
        relay,
        prefer_direct,
        direct_timeout_ms: config.connection.direct_timeout_ms,
        relay_timeout_ms: config.connection.relay_timeout_ms,
        id_server,
    };
    match headless {
        Some(seconds) => client::run_headless(client_config, seconds),
        None => app::run_client(client_config),
    }
}

fn run_relay(args: RelayArgs, config: &Config, store: &Store) -> Result<()> {
    relay::run(
        args.bind.unwrap_or_else(|| config.relay.bind.clone()),
        args.port.unwrap_or(config.relay.port),
        args.tcp_port.unwrap_or(config.relay.tcp_port),
        store.relay_secret()?,
        args.max_sessions
            .unwrap_or(config.relay.max_sessions as usize),
        args.max_bandwidth_mbps
            .unwrap_or(config.relay.max_bandwidth_mbps),
    )
}

fn run_service_command(args: ServiceArgs) -> Result<()> {
    match args.command {
        ServiceCommand::Install => service::install(),
        ServiceCommand::Uninstall => service::uninstall(),
        ServiceCommand::Start => service::start(),
        ServiceCommand::Stop => service::stop(),
        ServiceCommand::Status => service::status(),
        ServiceCommand::Sas => service::sas(),
        ServiceCommand::Run => service::run_dispatcher(),
    }
}

fn run_agent_command(args: AgentArgs) -> Result<()> {
    service::run_agent(
        args.pipe,
        args.data_dir.unwrap_or_else(service::service_data_dir),
    )
}

fn run_local(args: LocalCli, config: &Config) -> Result<()> {
    let mut kind = SourceKind::Display(config.host.display);
    let mut pipeline = pipeline_defaults(config);
    apply_pipeline(&args.pipeline, &mut kind, &mut pipeline);
    validate_pipeline(&pipeline)?;
    run_local_mode(LocalArgs {
        kind,
        pipeline,
        headless: args.headless,
    })
}

fn pipeline_defaults(config: &Config) -> PipelineConfig {
    PipelineConfig {
        fps: config.host.fps,
        max_width: config.host.max_width,
        jpeg_quality: config.host.jpeg_quality,
        strips: config.host.strips,
    }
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

fn is_loopback(bind: &str) -> bool {
    matches!(bind, "127.0.0.1" | "::1" | "localhost")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_defaults_to_gui() {
        let cli = Cli::try_parse_from(["opendesk"]).unwrap();
        assert!(cli.command.is_none());
        assert!(cli.local.is_empty());
    }

    #[test]
    fn cli_parses_host_id() {
        let cli = Cli::try_parse_from(["opendesk", "host", "--id", "123456789"]).unwrap();
        match cli.command {
            Some(Command::Host(args)) => assert_eq!(args.id.as_deref(), Some("123456789")),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn cli_rejects_invalid_id() {
        assert!(Cli::try_parse_from(["opendesk", "host", "--id", "123"]).is_err());
    }

    #[test]
    fn cli_parses_legacy_local_flags() {
        let cli = Cli::try_parse_from([
            "opendesk",
            "--test-pattern",
            "--headless",
            "5",
            "--fps",
            "10",
        ])
        .unwrap();
        assert!(cli.command.is_none());
        assert!(cli.local.pipeline.test_pattern);
        assert_eq!(cli.local.headless, Some(5.0));
        assert_eq!(cli.local.pipeline.fps, Some(10.0));
    }
}
