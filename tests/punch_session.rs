//! Phase 2 打洞/直连信令集成测试：ID 控制连接 + LookupPunch/PunchRequest + 自动直连。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use opendesk::client::{self, ClientConfig, ClientEvent};
use opendesk::config::Store;
use opendesk::host::{self, HostConfig};
use opendesk::ids;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ID: &str = "123456789";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
        "opendesk-punch-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn punch_signaling_connects_direct_and_reports_path() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .try_init();
    });

    let id_store = Store::at(temp_dir("id")).unwrap();
    let host_store = Store::at(temp_dir("host")).unwrap();
    let client_store = Store::at(temp_dir("client")).unwrap();

    let id_stop = Arc::new(AtomicBool::new(false));
    let id_server =
        ids::start_server(&id_store, "127.0.0.1", 0, Arc::clone(&id_stop), None).unwrap();
    let id_addr = id_server.local_addr.to_string();

    let host_stop = Arc::new(AtomicBool::new(false));
    let config = HostConfig {
        bind: "127.0.0.1".into(),
        port: 0,
        source: opendesk::SourceKind::TestPattern,
        pipeline: opendesk::PipelineConfig::default(),
        require_auth: true,
        inject: false,
        token: Some(TOKEN.into()),
        audio: false,
        audio_enabled: None,
        audio_bitrate_kbps: 48,
        id: Some(ID.into()),
        id_server: Some(id_addr.clone()),
        relay: None,
        relay_tcp: None,
        events: None,
        stop: Some(Arc::clone(&host_stop)),
        sas_tx: None,
    };
    let host = host::start_with_store(host_store, config).unwrap();

    // 等主机注册 + 控制连接（LookupPunch 才有候选）。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut ready = false;
    while Instant::now() < deadline {
        if ids::lookup(&id_addr, ID).ok().flatten().is_some() {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(ready, "主机未在 15 s 内注册 ID");

    let (event_tx, event_rx) = crossbeam_channel::bounded(64);
    let (_input_tx, input_rx) = tokio::sync::mpsc::channel(64);
    let client_stop = Arc::new(AtomicBool::new(false));
    let client_config = ClientConfig {
        addr: ID.into(),
        token: TOKEN.into(),
        reset_pin: false,
        audio: false,
        audio_enabled: None,
        relay: false,
        prefer_direct: true,
        direct_timeout_ms: 1500,
        relay_timeout_ms: 3000,
        id_server: id_addr.clone(),
    };
    let client_join = client::spawn_with_store(
        client_config,
        client_store,
        event_tx,
        input_rx,
        Arc::clone(&client_stop),
    );

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut path = None;
    while Instant::now() < deadline && path.is_none() {
        if let Ok(event) = event_rx.recv_timeout(Duration::from_millis(200))
            && let ClientEvent::Connected { path: actual, .. } = event
        {
            path = Some(actual);
        }
    }
    assert_eq!(path, Some("direct"), "自动策略应走打洞/直连");

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < 3 && Instant::now() < deadline {
        if let Ok(ClientEvent::Frame(frame)) = event_rx.recv_timeout(Duration::from_millis(500)) {
            assert_eq!((frame.width, frame.height), (1280, 720));
            frames += 1;
        }
    }
    assert!(frames >= 3, "直连路径只收到 {frames} 帧");

    client_stop.store(true, Ordering::Relaxed);
    let _ = client_join.join();
    host_stop.store(true, Ordering::Relaxed);
    host.stop();
    let _ = host.join();
    id_stop.store(true, Ordering::Relaxed);
    let _ = id_server.join();
}
