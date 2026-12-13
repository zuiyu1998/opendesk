//! Windows 服务化（Phase A）：服务监控活动会话、拉起用户会话 agent，并通过命名管道做心跳。
//!
//! 设计边界：
//! - 服务以 LocalSystem 运行，只负责生命周期/会话选择/看护，不直接捕获桌面；
//! - agent 在用户会话内运行现有 `host`，负责捕获/注入/音频/网络；
//! - 服务与 agent 通过随机命名管道心跳；agent 退出或无心跳时服务重启；
//! - 不做登录界面/UAC/多会话（Phase B/C）。
//!
//! 安装/卸载需要管理员权限；服务数据目录为 `%ProgramData%\opendesk`。

use std::path::PathBuf;

#[cfg(not(windows))]
use anyhow::{Result, bail};

pub const SERVICE_NAME: &str = "opendesk-service";
pub const SERVICE_DISPLAY_NAME: &str = "opendesk service";

pub fn service_data_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("opendesk")
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, bail};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
    use tracing::{info, warn};
    use windows_service::service::{
        ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
        ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
    };
    use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
    use windows_service::service_dispatcher;
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
    use windows_service::{define_windows_service, service::ServiceControlAccept as Accept};
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::RemoteDesktop::{
        WTSGetActiveConsoleSessionId, WTSQueryUserToken,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessAsUserW, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

    use crate::config::{self, Config, Store};
    use crate::host::{self, HostConfig};
    use crate::pipeline::PipelineConfig;
    use crate::relay;
    use crate::{SourceKind, logging};

    const PIPE_PREFIX: &str = r"\\.\pipe\opendesk-service-";
    const HEARTBEAT_TIMEOUT: Duration = Duration::from_secs(15);
    const POLL_INTERVAL: Duration = Duration::from_secs(2);

    define_windows_service!(ffi_service_main, service_main);

    pub fn run_dispatcher() -> Result<()> {
        service_dispatcher::start(super::SERVICE_NAME, ffi_service_main)
            .map_err(|err| anyhow::anyhow!("启动服务分发器失败: {err}"))
    }

    fn service_main(_arguments: Vec<OsString>) {
        if let Err(err) = run_service() {
            // 服务没有控制台；尽量写入服务数据目录日志
            eprintln!("[service] 运行失败: {err:#}");
        }
    }

    fn run_service() -> Result<()> {
        let service_dir = super::service_data_dir();
        std::fs::create_dir_all(&service_dir)
            .with_context(|| format!("无法创建服务数据目录 {}", service_dir.display()))?;
        let _log_guard = logging::init("info", &service_dir.join("logs")).ok();

        let stop = Arc::new(AtomicBool::new(false));
        let handler_stop = Arc::clone(&stop);
        let event_handler = move |event| -> ServiceControlHandlerResult {
            match event {
                ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
                ServiceControl::Stop | ServiceControl::Shutdown => {
                    handler_stop.store(true, Ordering::SeqCst);
                    ServiceControlHandlerResult::NoError
                }
                _ => ServiceControlHandlerResult::NotImplemented,
            }
        };
        let status_handle = service_control_handler::register(super::SERVICE_NAME, event_handler)
            .map_err(|err| anyhow::anyhow!("注册服务控制处理器失败: {err}"))?;
        set_status(
            &status_handle,
            ServiceState::Running,
            Accept::STOP | Accept::SHUTDOWN,
        )?;
        info!(service_dir = %service_dir.display(), "opendesk 服务已启动");

        let result = session_loop(&service_dir, &stop);
        let _ = set_status(&status_handle, ServiceState::StopPending, Accept::empty());
        if let Err(err) = &result {
            warn!(error = %err, "服务循环异常退出");
        }
        let _ = set_status(&status_handle, ServiceState::Stopped, Accept::empty());
        info!("opendesk 服务已停止");
        result
    }

    fn set_status(
        handle: &windows_service::service_control_handler::ServiceStatusHandle,
        state: ServiceState,
        controls: ServiceControlAccept,
    ) -> Result<()> {
        handle
            .set_service_status(ServiceStatus {
                service_type: ServiceType::OWN_PROCESS,
                current_state: state,
                controls_accepted: controls,
                exit_code: ServiceExitCode::NO_ERROR,
                checkpoint: 0,
                wait_hint: Duration::default(),
                process_id: None,
            })
            .map_err(|err| anyhow::anyhow!("设置服务状态失败: {err}"))
    }

    struct AgentProcess {
        process: HANDLE,
        pipe: String,
        heartbeat: Arc<Mutex<Instant>>,
    }

    impl AgentProcess {
        fn alive(&self) -> bool {
            unsafe { WaitForSingleObject(self.process, 0) != WAIT_OBJECT_0 }
        }

        fn heartbeat_ok(&self) -> bool {
            self.heartbeat
                .lock()
                .map(|seen| seen.elapsed() < HEARTBEAT_TIMEOUT)
                .unwrap_or(false)
        }

        fn stop(&mut self) {
            unsafe {
                let _ = TerminateProcess(self.process, 1);
                let _ = WaitForSingleObject(self.process, 5_000);
                let _ = CloseHandle(self.process);
            }
            self.process = std::ptr::null_mut();
        }
    }

    impl Drop for AgentProcess {
        fn drop(&mut self) {
            if !self.process.is_null() {
                self.stop();
            }
        }
    }

    fn session_loop(service_dir: &Path, stop: &AtomicBool) -> Result<()> {
        let mut agent: Option<AgentProcess> = None;
        let mut last_session = u32::MAX;
        let mut next_retry = Instant::now();

        while !stop.load(Ordering::SeqCst) {
            let session = unsafe { WTSGetActiveConsoleSessionId() };
            if session == u32::MAX {
                if let Some(mut current) = agent.take() {
                    current.stop();
                }
                last_session = u32::MAX;
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }

            let session_changed = session != last_session;
            let unhealthy = agent
                .as_ref()
                .is_some_and(|current| !current.alive() || !current.heartbeat_ok());
            if session_changed || unhealthy || agent.is_none() {
                if let Some(mut current) = agent.take() {
                    current.stop();
                }
                last_session = session;
                if Instant::now() >= next_retry {
                    match spawn_agent(session, service_dir) {
                        Ok(current) => {
                            info!(
                                session,
                                pid = ?process_id(current.process),
                                pipe = %current.pipe,
                                "已在用户会话启动 agent"
                            );
                            agent = Some(current);
                        }
                        Err(err) => {
                            warn!(session, error = %err, "启动会话 agent 失败");
                            next_retry = Instant::now() + Duration::from_secs(5);
                        }
                    }
                }
            }

            std::thread::sleep(POLL_INTERVAL);
        }

        if let Some(mut current) = agent.take() {
            current.stop();
        }
        Ok(())
    }

    fn process_id(process: HANDLE) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(process) }
    }

    fn user_data_dir(token: HANDLE) -> Option<PathBuf> {
        let mut buffer = vec![0u16; 32_768];
        let mut size = buffer.len() as u32;
        let ok = unsafe { GetUserProfileDirectoryW(token, buffer.as_mut_ptr(), &mut size) };
        if ok == 0 {
            return None;
        }
        let len = buffer
            .iter()
            .position(|&value| value == 0)
            .unwrap_or(size as usize);
        let profile = PathBuf::from(String::from_utf16_lossy(&buffer[..len]));
        Some(profile.join("AppData").join("Roaming").join("opendesk"))
    }

    fn spawn_agent(session: u32, fallback_dir: &Path) -> Result<AgentProcess> {
        let mut token: HANDLE = std::ptr::null_mut();
        let ok = unsafe { WTSQueryUserToken(session, &mut token) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error()).context("WTSQueryUserToken 失败");
        }

        // agent 以用户身份运行，数据目录优先使用该用户的 %APPDATA%\opendesk，
        // 避免 SYSTEM 创建的 ProgramData 目录让普通用户无法写 token/证书。
        let data_dir = user_data_dir(token).unwrap_or_else(|| fallback_dir.to_path_buf());

        let pipe = format!(
            "{PIPE_PREFIX}{}",
            config::hex_encode(&config::random_bytes(8))
        );
        let heartbeat = start_pipe_server(&pipe)?;

        let exe = std::env::current_exe().context("读取当前 exe 路径失败")?;
        let command = format!(
            "\"{}\" agent --pipe \"{}\" --data-dir \"{}\"",
            exe.display(),
            pipe,
            data_dir.display()
        );
        let mut command_w: Vec<u16> = command.encode_utf16().chain(Some(0)).collect();
        let app_w: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let created = unsafe {
            CreateProcessAsUserW(
                token,
                app_w.as_ptr(),
                command_w.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            )
        };
        unsafe {
            let _ = CloseHandle(token);
        }
        if created == 0 {
            return Err(std::io::Error::last_os_error()).context("CreateProcessAsUserW 失败");
        }
        unsafe {
            let _ = CloseHandle(info.hThread);
        }

        Ok(AgentProcess {
            process: info.hProcess,
            pipe,
            heartbeat,
        })
    }

    fn start_pipe_server(pipe_name: &str) -> Result<Arc<Mutex<Instant>>> {
        let heartbeat = Arc::new(Mutex::new(Instant::now()));
        let heartbeat_for_thread = Arc::clone(&heartbeat);
        let pipe_name = pipe_name.to_string();
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();

        std::thread::Builder::new()
            .name("opendesk-service-pipe".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(err) => {
                        let _ = ready_tx.send(Err(anyhow::anyhow!("创建管道运行时失败: {err}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let mut server = match ServerOptions::new().create(&pipe_name) {
                        Ok(server) => server,
                        Err(err) => {
                            let _ = ready_tx.send(Err(anyhow::anyhow!("创建命名管道失败: {err}")));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    if server.connect().await.is_err() {
                        return;
                    }
                    if let Ok(mut seen) = heartbeat_for_thread.lock() {
                        *seen = Instant::now();
                    }
                    let mut buffer = [0u8; 128];
                    loop {
                        match server.read(&mut buffer).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if let Ok(mut seen) = heartbeat_for_thread.lock() {
                                    *seen = Instant::now();
                                }
                            }
                        }
                    }
                });
            })
            .context("创建管道线程失败")?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(heartbeat),
            Ok(Err(err)) => Err(err),
            Err(_) => bail!("命名管道创建超时"),
        }
    }

    pub fn install() -> Result<()> {
        let manager = ServiceManager::local_computer(
            None::<&str>,
            ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
        )
        .map_err(|err| anyhow::anyhow!("连接服务管理器失败（需要管理员权限）: {err}"))?;
        let exe = std::env::current_exe().context("读取当前 exe 路径失败")?;
        let info = ServiceInfo {
            name: OsString::from(super::SERVICE_NAME),
            display_name: OsString::from(super::SERVICE_DISPLAY_NAME),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: exe,
            launch_arguments: vec![OsString::from("service"), OsString::from("run")],
            dependencies: vec![],
            account_name: None,
            account_password: None,
        };
        let service = manager
            .create_service(&info, ServiceAccess::CHANGE_CONFIG)
            .map_err(|err| anyhow::anyhow!("创建服务失败（可能已存在）: {err}"))?;
        service
            .set_description("opendesk 系统服务：在活动用户会话中启动主机 agent")
            .map_err(|err| anyhow::anyhow!("设置服务描述失败: {err}"))?;
        println!("已安装服务 {}", super::SERVICE_NAME);
        println!("服务日志/回退目录: {}", super::service_data_dir().display());
        println!("agent 数据目录: <用户>\\AppData\\Roaming\\opendesk（启动时解析）");
        println!("启动: opendesk service start");
        Ok(())
    }

    pub fn uninstall() -> Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|err| anyhow::anyhow!("连接服务管理器失败: {err}"))?;
        let service = manager
            .open_service(
                super::SERVICE_NAME,
                ServiceAccess::QUERY_STATUS | ServiceAccess::STOP | ServiceAccess::DELETE,
            )
            .map_err(|err| anyhow::anyhow!("打开服务失败: {err}"))?;
        service
            .delete()
            .map_err(|err| anyhow::anyhow!("删除服务失败: {err}"))?;
        if service
            .query_status()
            .map(|status| status.current_state != ServiceState::Stopped)
            .unwrap_or(false)
        {
            let _ = service.stop();
        }
        println!("已删除服务 {}", super::SERVICE_NAME);
        Ok(())
    }

    pub fn start() -> Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|err| anyhow::anyhow!("连接服务管理器失败: {err}"))?;
        let service = manager
            .open_service(super::SERVICE_NAME, ServiceAccess::START)
            .map_err(|err| anyhow::anyhow!("打开服务失败: {err}"))?;
        service
            .start::<OsString>(&[])
            .map_err(|err| anyhow::anyhow!("启动服务失败: {err}"))?;
        println!("已请求启动 {}", super::SERVICE_NAME);
        Ok(())
    }

    pub fn stop() -> Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|err| anyhow::anyhow!("连接服务管理器失败: {err}"))?;
        let service = manager
            .open_service(super::SERVICE_NAME, ServiceAccess::STOP)
            .map_err(|err| anyhow::anyhow!("打开服务失败: {err}"))?;
        service
            .stop()
            .map_err(|err| anyhow::anyhow!("停止服务失败: {err}"))?;
        println!("已请求停止 {}", super::SERVICE_NAME);
        Ok(())
    }

    pub fn status() -> Result<()> {
        let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
            .map_err(|err| anyhow::anyhow!("连接服务管理器失败: {err}"))?;
        let service = manager
            .open_service(super::SERVICE_NAME, ServiceAccess::QUERY_STATUS)
            .map_err(|err| anyhow::anyhow!("打开服务失败: {err}"))?;
        let status = service
            .query_status()
            .map_err(|err| anyhow::anyhow!("查询服务状态失败: {err}"))?;
        println!("{}: {:?}", super::SERVICE_NAME, status.current_state);
        Ok(())
    }

    /// agent 进程入口：在用户会话中运行 host，并通过命名管道发送心跳。
    pub fn run_agent(pipe_name: String, data_dir: PathBuf) -> Result<()> {
        std::fs::create_dir_all(&data_dir)
            .with_context(|| format!("无法创建 agent 数据目录 {}", data_dir.display()))?;
        let store = Store::at(&data_dir)?;
        let (config, _) = Config::load(&store)?;
        let _log_guard = logging::init(&config.log.level, &config.log_dir(&store)).ok();

        let stop = Arc::new(AtomicBool::new(false));
        let id = if config.id.enabled {
            Some(store.instance_id()?)
        } else {
            None
        };
        let host_config = HostConfig {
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
            audio: config.audio.enabled,
            audio_enabled: None,
            audio_bitrate_kbps: config.audio.bitrate_kbps,
            id: id.clone(),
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
            stop: Some(Arc::clone(&stop)),
        };
        let handle = host::start_with_store(store, host_config).context("agent 启动 host 失败")?;
        info!(id = ?id, data_dir = %data_dir.display(), "agent 已启动 host");

        let pipe_result = run_pipe_client(&pipe_name, &stop);
        stop.store(true, Ordering::SeqCst);
        handle.stop();
        let join_result = handle.join();
        pipe_result?;
        join_result
    }

    fn run_pipe_client(pipe_name: &str, stop: &AtomicBool) -> Result<()> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("创建 agent 管道运行时失败")?;
        runtime.block_on(async move {
            let mut client = None;
            for _ in 0..50 {
                match ClientOptions::new().open(pipe_name) {
                    Ok(pipe) => {
                        client = Some(pipe);
                        break;
                    }
                    Err(err) => {
                        if stop.load(Ordering::SeqCst) {
                            return Err(anyhow::anyhow!("agent 已请求停止"));
                        }
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        let _ = err;
                    }
                }
            }
            let mut client = client.context("连接服务命名管道失败")?;
            client.write_all(b"READY\n").await?;
            loop {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Err(err) = client.write_all(b"PING\n").await {
                    return Err(anyhow::anyhow!("服务心跳失败: {err}"));
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Ok(())
        })
    }

    // 保留给未来 Phase B 的会话切换/登录界面逻辑。
    #[allow(dead_code)]
    fn session_label(session: u32) -> String {
        format!("session-{session}")
    }

    #[allow(dead_code)]
    fn _unused_path(_: &OsStr) {}
}

#[cfg(windows)]
pub use windows_impl::{install, run_agent, run_dispatcher, start, status, stop, uninstall};

#[cfg(not(windows))]
pub fn run_dispatcher() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn install() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn uninstall() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn start() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn stop() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn status() -> Result<()> {
    bail!("Windows 服务仅支持 Windows")
}

#[cfg(not(windows))]
pub fn run_agent(_pipe_name: String, _data_dir: PathBuf) -> Result<()> {
    bail!("Windows agent 仅支持 Windows")
}
