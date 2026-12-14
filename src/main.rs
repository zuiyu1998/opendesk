//! opendesk 命令行入口。
//!
//! 用法：
//! ```text
//! opendesk                                           # 图形启动器（GUI）
//! opendesk host [--bind ADDR] [--port N] [--id ID] [--no-audio] [--relay ADDR] ...
//! opendesk connect <HOST:PORT|ID> [--token HEX] [--no-audio] [--relay] ...
//! opendesk id-server [--bind ADDR] [--port N] [--relay ADDR]  # ID 服务
//! opendesk relay [--bind ADDR] [--port N]                     # 中继服务
//! opendesk service <install|start|stop|status|uninstall|run>  # Windows 服务
//! opendesk agent --pipe NAME [--data-dir DIR]                 # 用户会话 agent（服务拉起）
//! opendesk local [--test-pattern] ... [--headless SECS]   # 本机回环
//! ```

use anyhow::{Context, Result, bail};
use opendesk::config::{Config, Store, valid_instance_id};
use opendesk::{
    ClientConfig, HostConfig, PipelineConfig, SourceKind, app, capture, client, host, ids, logging,
    pipeline, relay, service,
};

fn main() -> Result<()> {
    capture::init_process_dpi_awareness();

    let args: Vec<String> = std::env::args().skip(1).collect();
    // service/agent 自己按服务/用户数据目录初始化日志；主入口不要抢先设置全局 subscriber。
    let internal = matches!(args.first().map(String::as_str), Some("service" | "agent"));

    let store = Store::default_store()?;
    let (config, config_path) = Config::load(&store)?;
    let log_dir = config.log_dir(&store);
    let _guard = if internal {
        None
    } else {
        Some(logging::init(&config.log.level, &log_dir)?)
    };
    tracing::info!(config = %config_path.display(), log_dir = %log_dir.display(), "配置已加载");

    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("host") => run_host(args, &config),
        Some("connect") => run_connect(args, &config),
        Some("id-server") => run_id_server(args, &config, &store),
        Some("relay") => run_relay(args, &config, &store),
        Some("service") => run_service_command(args),
        Some("agent") => run_agent_command(args),
        Some("local") => run_local(args, &config),
        Some("-h" | "--help") => {
            print_help();
            Ok(())
        }
        Some(flag) if flag.starts_with("--") => {
            let local = parse_local(flag.to_string(), args, &config)?;
            run_local_mode(local)
        }
        Some(other) => bail!("未知子命令 {other}；使用 --help 查看用法"),
        None => run_launcher(&config, &store),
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

fn run_host(mut args: impl Iterator<Item = String>, config: &Config) -> Result<()> {
    let mut host_config = HostConfig {
        bind: config.host.bind.clone(),
        port: config.host.port,
        source: SourceKind::Display(config.host.display),
        pipeline: pipeline_defaults(config),
        require_auth: true,
        inject: true,
        token: None,
        audio: config.audio.enabled,
        audio_enabled: None,
        audio_bitrate_kbps: config.audio.bitrate_kbps,
        id: None,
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
            "--id" => {
                let id = next_value(&mut args, "--id")?;
                if !valid_instance_id(&id) {
                    bail!("--id 必须是 6–12 位数字，收到 {id}");
                }
                host_config.id = Some(id);
            }
            "--id-server" => host_config.id_server = Some(next_value(&mut args, "--id-server")?),
            "--no-id" => host_config.id_server = None,
            "--relay" => host_config.relay = Some(next_value(&mut args, "--relay")?),
            "--relay-tcp" => host_config.relay_tcp = Some(next_value(&mut args, "--relay-tcp")?),
            "--no-relay" => {
                host_config.relay = None;
                host_config.relay_tcp = None;
            }
            "--no-audio" => host_config.audio = false,
            "--audio-bitrate" => {
                host_config.audio_bitrate_kbps = parse_value(&mut args, "--audio-bitrate")?
            }
            "--no-auth" => no_auth = true,
            "-h" | "--help" => {
                print_host_help();
                return Ok(());
            }
            other => bail!("host 未知参数 {other}；使用 `opendesk host --help` 查看用法"),
        }
    }

    if let Some(relay_addr) = &host_config.relay
        && host_config.relay_tcp.is_none()
    {
        host_config.relay_tcp = Some(relay::tcp_addr_for(relay_addr, config.relay.tcp_port));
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
    let configured_addr = config.client.last_host.clone();
    let mut positional_addr: Option<String> = None;
    let mut token = config.client.token.clone().unwrap_or_default();
    let mut id_server = if config.id.enabled {
        config.id.server.clone()
    } else {
        String::new()
    };
    let mut reset_pin = false;
    let mut headless = None;
    let mut audio = config.audio.enabled;
    let mut force_audio = false;
    let mut explicit_id = None;
    let mut relay = false;
    let mut prefer_direct = config.connection.prefer_direct;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--token" => token = next_value(&mut args, "--token")?,
            "--reset-pin" => reset_pin = true,
            "--headless" => headless = Some(parse_value(&mut args, "--headless")?),
            "--id" => {
                let id = next_value(&mut args, "--id")?;
                if !valid_instance_id(&id) {
                    bail!("--id 必须是 6–12 位数字，收到 {id}");
                }
                explicit_id = Some(id);
            }
            "--id-server" => id_server = next_value(&mut args, "--id-server")?,
            "--relay" => relay = true,
            "--no-relay" => relay = false,
            "--no-direct" => prefer_direct = false,
            "--direct" => prefer_direct = true,
            "--no-audio" => audio = false,
            "--audio" => {
                audio = true;
                force_audio = true;
            }
            "-h" | "--help" => {
                print_connect_help();
                return Ok(());
            }
            other if !other.starts_with('-') => {
                if positional_addr.is_some() {
                    bail!("connect 只接受一个连接目标（位置参数或 --id 二选一）");
                }
                positional_addr = Some(other.to_string());
            }
            other => bail!("connect 未知参数 {other}；使用 `opendesk connect --help` 查看用法"),
        }
    }

    if explicit_id.is_some() && positional_addr.is_some() {
        bail!("不能同时使用 --id 和位置参数指定连接目标");
    }
    // 优先级：--id > 位置参数 > 配置里的 [client].last_host
    let addr = explicit_id
        .or(positional_addr)
        .or(configured_addr)
        .context(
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
        reset_pin,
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

fn run_id_server(
    mut args: impl Iterator<Item = String>,
    config: &Config,
    store: &Store,
) -> Result<()> {
    let mut bind = "0.0.0.0".to_string();
    let mut port = ids::DEFAULT_PORT;
    let mut relay_enabled = config.relay.enabled;
    let mut relay_addr = config.relay.server.clone();
    // 端口可以沿用配置里的 [id].server（如 127.0.0.1:47821）；监听地址默认全网卡，
    // 便于局域网客户端访问，可用 --bind 收窄。
    if config.id.enabled
        && let Some((_, configured)) = config.id.server.rsplit_once(':')
        && let Ok(configured) = configured.parse::<u16>()
    {
        port = configured;
    }

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => bind = next_value(&mut args, "--bind")?,
            "--port" => port = parse_value(&mut args, "--port")?,
            "--relay" => {
                relay_enabled = true;
                relay_addr = next_value(&mut args, "--relay")?;
            }
            "--no-relay" => relay_enabled = false,
            "-h" | "--help" => {
                print_id_help();
                return Ok(());
            }
            other => bail!("id-server 未知参数 {other}；使用 `opendesk id-server --help` 查看用法"),
        }
    }
    let relay = if relay_enabled {
        let tcp_addr = relay::tcp_addr_for(&relay_addr, config.relay.tcp_port);
        Some(ids::IdRelay {
            addr: relay_addr,
            tcp_addr,
            secret: store.relay_secret()?,
        })
    } else {
        None
    };
    ids::run_server(bind, port, relay)
}

fn run_relay(mut args: impl Iterator<Item = String>, config: &Config, store: &Store) -> Result<()> {
    let mut bind = config.relay.bind.clone();
    let mut port = config.relay.port;
    let mut tcp_port = config.relay.tcp_port;
    let mut max_sessions = config.relay.max_sessions as usize;
    let mut max_bandwidth_mbps = config.relay.max_bandwidth_mbps;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => bind = next_value(&mut args, "--bind")?,
            "--port" => port = parse_value(&mut args, "--port")?,
            "--tcp-port" => tcp_port = parse_value(&mut args, "--tcp-port")?,
            "--max-sessions" => max_sessions = parse_value(&mut args, "--max-sessions")?,
            "--max-bandwidth-mbps" => {
                max_bandwidth_mbps = parse_value(&mut args, "--max-bandwidth-mbps")?
            }
            "-h" | "--help" => {
                print_relay_help();
                return Ok(());
            }
            other => bail!("relay 未知参数 {other}；使用 `opendesk relay --help` 查看用法"),
        }
    }
    relay::run(
        bind,
        port,
        tcp_port,
        store.relay_secret()?,
        max_sessions,
        max_bandwidth_mbps,
    )
}

fn run_service_command(mut args: impl Iterator<Item = String>) -> Result<()> {
    let Some(command) = args.next() else {
        print_service_help();
        return Ok(());
    };
    match command.as_str() {
        "install" => service::install(),
        "uninstall" => service::uninstall(),
        "start" => service::start(),
        "stop" => service::stop(),
        "status" => service::status(),
        "sas" => service::sas(),
        "run" => service::run_dispatcher(),
        "-h" | "--help" => {
            print_service_help();
            Ok(())
        }
        other => bail!("service 未知子命令 {other}；使用 `opendesk service --help` 查看用法"),
    }
}

fn run_agent_command(mut args: impl Iterator<Item = String>) -> Result<()> {
    let mut pipe = None;
    let mut data_dir = service::service_data_dir();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--pipe" => pipe = Some(next_value(&mut args, "--pipe")?),
            "--data-dir" => {
                data_dir = std::path::PathBuf::from(next_value(&mut args, "--data-dir")?)
            }
            "-h" | "--help" => {
                print_agent_help();
                return Ok(());
            }
            other => bail!("agent 未知参数 {other}；使用 `opendesk agent --help` 查看用法"),
        }
    }
    let pipe = pipe.context("agent 缺少 --pipe（由服务自动传入）")?;
    service::run_agent(pipe, data_dir)
}

fn run_local(mut args: impl Iterator<Item = String>, config: &Config) -> Result<()> {
    let mut kind = SourceKind::Display(config.host.display);
    let mut pipeline = pipeline_defaults(config);
    let mut headless = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--test-pattern" => kind = SourceKind::TestPattern,
            "--display" => kind = SourceKind::Display(parse_value(&mut args, "--display")?),
            "--fps" => pipeline.fps = parse_value(&mut args, "--fps")?,
            "--max-width" => pipeline.max_width = parse_value(&mut args, "--max-width")?,
            "--quality" => pipeline.jpeg_quality = parse_value(&mut args, "--quality")?,
            "--strips" => pipeline.strips = parse_value(&mut args, "--strips")?,
            "--headless" => headless = Some(parse_value(&mut args, "--headless")?),
            "-h" | "--help" => {
                print_local_help();
                return Ok(());
            }
            other => bail!("local 未知参数 {other}；使用 `opendesk local --help` 查看用法"),
        }
    }

    validate_pipeline(&pipeline)?;
    run_local_mode(LocalArgs {
        kind,
        pipeline,
        headless,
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

fn parse_local(
    first: String,
    mut args: impl Iterator<Item = String>,
    config: &Config,
) -> Result<LocalArgs> {
    let mut kind = SourceKind::Display(config.host.display);
    let mut pipeline = pipeline_defaults(config);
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
                print_local_help();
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
        "opendesk — Rust + Bevy 远程桌面（0.0.1：GUI 启动器 / 按 ID 连接 / 音频）\n\
         \n\
         用法:\n\
           opendesk                          打开图形启动器（主机共享 + 连接远程）\n\
           opendesk host [选项]              启动主机（被控端）\n\
           opendesk connect <ID|HOST:PORT>   连接主机（ID 或地址）\n\
           opendesk id-server [选项]         启动 ID 服务（把数字 ID 解析成主机地址）\n\
           opendesk relay [选项]             启动中继服务（打洞失败时转发加密字节流）\n\
           opendesk service [子命令]         Windows 服务化（安装/启动/停止/状态）\n\
           opendesk agent --pipe NAME        由服务在用户会话中拉起的 agent\n\
           opendesk local [选项]             本机画面回环\n\
         \n\
         配置文件: %APPDATA%\\opendesk\\config.toml（OPENDESK_HOME 可覆盖目录）\n\
         日志: 数据目录下 logs/opendesk.log（按天滚动）\n\
         \n\
         常用示例:\n\
           opendesk id-server --bind 0.0.0.0 --port 47821 --relay 127.0.0.1:47822\n\
           opendesk relay --bind 0.0.0.0 --port 47822\n\
           opendesk host --id 123456789 --id-server 192.168.1.2:47821 --relay 192.168.1.2:47822\n\
           opendesk connect 123456789 --token <TOKEN> --relay\n\
         \n\
         窗口快捷键: F3 统计叠加 / F11 全屏 / F12 返回启动器（断开）/ R 重连\n\
         子命令帮助: opendesk host --help / connect --help / id-server --help / local --help"
    );
}

fn print_host_help() {
    println!(
        "opendesk host — 启动主机（被控端），等待客户端连接\n\
         \n\
         用法: opendesk host [选项]\n\
         \n\
         选项:\n\
           --bind ADDR          监听地址，默认 0.0.0.0\n\
           --port PORT          监听端口，默认 47820\n\
           --test-pattern       使用合成画面（无屏幕环境）\n\
           --display N          显示器序号，默认 0\n\
           --fps N              目标帧率，默认 20\n\
           --max-width N        输出最大宽度，默认 1920\n\
           --quality N          JPEG 质量 1-100，默认 70\n\
           --strips N           条纹并行数 1-16，默认 4\n\
           --token HEX          使用指定配对令牌（默认读取数据目录 token 文件）\n\
           --id ID              指定 6–12 位数字 ID（默认使用数据目录 id 文件）\n\
           --id-server ADDR     ID 服务地址（默认取 config.toml 的 [id].server）\n\
           --no-id              不注册 ID（客户端只能按地址连接）\n\
           --relay ADDR         中继地址（默认取 [relay].enabled/server）\n\
           --relay-tcp ADDR     中继 TCP/TLS 地址（UDP 被封时回退；默认按 [relay].tcp_port 推导）\n\
           --no-relay           不建立中继反向隧道\n\
           --no-audio           不采集/发送系统声音\n\
           --audio-bitrate N    音频 Opus 码率 kbps，默认 48\n\
           --no-auth            关闭认证（仅允许 --bind 回环地址）"
    );
}

fn print_connect_help() {
    println!(
        "opendesk connect — 连接主机并显示远程画面\n\
         \n\
         用法: opendesk connect <ID|HOST:PORT> [选项]\n\
         \n\
         选项:\n\
           --id ID          6–12 位数字 ID（与位置参数二选一）\n\
           --id-server ADDR 按 ID 连接时使用的 ID 服务地址\n\
           --relay          强制走中继（需要按 ID 连接）\n\
           --no-relay       不强制中继（仍按直连优先策略自动回退）\n\
           --no-direct      跳过直连/打洞，直接走中继\n\
           --direct         强制直连优先（默认）\n\
           --token HEX      配对令牌（主机启动时打印；也可写在 config.toml 的 [client].token）\n\
           --reset-pin      主机证书指纹变化时重新固定（TOFU）\n\
           --no-audio       不播放主机音频\n\
           --audio          强制开启音频（含 --headless）\n\
           --headless SECS  无 GUI 压测模式：连接后运行指定秒数并输出帧率/延迟/内存统计\n\
         \n\
         快捷键: F3 统计叠加 / F11 全屏 / F12 断开 / R 重连"
    );
}

fn print_id_help() {
    println!(
        "opendesk id-server — 启动 ID 服务（把 6–12 位数字 ID 解析成主机 ip:port）\n\
         \n\
         用法: opendesk id-server [选项]\n\
         \n\
         选项:\n\
           --bind ADDR   监听地址，默认 0.0.0.0\n\
           --port PORT   监听端口，默认 47821（UDP/QUIC）\n\
           --relay ADDR  启用中继票据签发，并下发该中继地址（需与中继共享 relay.secret）\n\
           --no-relay    关闭中继票据签发\n\
         \n\
         说明: ID 服务只做地址解析与中继票据签发，不承担认证；主机证书指纹仍由客户端 TOFU 固定。\n\
              主机每 10 s 续约一次，租约 45 s；ID 由首个注册者的 secret 保护。"
    );
}

fn print_relay_help() {
    println!(
        "opendesk relay — 中继服务（主机反向隧道 + 客户端连接，按会话配对字节流）\n\
         \n\
         用法: opendesk relay [选项]\n\
         \n\
         选项:\n\
           --bind ADDR          监听地址，默认 0.0.0.0\n\
           --port PORT          监听端口，默认 47822（UDP/QUIC）\n\
           --tcp-port PORT      TCP/TLS 回退端口，默认 47823（公网可设为 443）\n\
           --max-sessions N     最大并发中继会话，默认 1024\n\
           --max-bandwidth-mbps N  每会话带宽上限（0 = 不限）\n\
         \n\
         说明: 中继只转发密文；主机与客户端在配对流内再做一次 TLS 1.3，\n\
               中继无法解密。ID 服务与中继必须共享同一 relay.secret\n\
               （默认数据目录下 relay.secret，可复制到另一台服务器）。"
    );
}

fn print_service_help() {
    println!(
        "opendesk service — Windows 服务化（Phase A）\n\
         \n\
         用法: opendesk service <install|uninstall|start|stop|status|sas|run>\n\
         \n\
         说明:\n\
           服务以 LocalSystem 运行，监控活动控制台会话，拉起用户会话 agent；\n\
           agent 运行现有 host 并通过命名管道发送心跳。\n\
           服务日志/回退目录 %ProgramData%\\opendesk；agent 数据目录 %APPDATA%\\opendesk。\n\
           `sas` 本地触发 Ctrl+Alt+Del（SendSAS），需服务权限与系统策略允许。\n\
         \n\
         安装/卸载需要管理员权限；安装后需先配置用户数据目录下的 config.toml。"
    );
}

fn print_agent_help() {
    println!(
        "opendesk agent — 由服务在用户会话中启动的主机 agent\n\
         \n\
         用法: opendesk agent --pipe <命名管道> [--data-dir <目录>]\n\
         \n\
         说明: 通常不直接运行；服务会自动传入 --pipe 和 --data-dir。\n\
               agent 运行 host 并每 5 s 发送心跳，服务在无心跳/进程退出时重启。"
    );
}

fn print_local_help() {
    println!(
        "opendesk local — 本机画面回环（M1）\n\
         \n\
         用法: opendesk local [选项]\n\
         \n\
         选项:\n\
           --test-pattern   使用合成画面\n\
           --display N      显示器序号（仅支持 0）\n\
           --fps N          目标帧率，默认 20\n\
           --max-width N    输出最大宽度，默认 1920\n\
           --quality N      JPEG 质量 1-100，默认 70\n\
           --strips N       条纹并行数 1-16，默认 4\n\
           --headless SECS  无窗口运行并输出统计，低于 18 fps 时退出码 2"
    );
}
