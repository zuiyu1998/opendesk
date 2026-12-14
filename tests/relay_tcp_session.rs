//! Phase 3 TCP/TLS 中继回退集成测试：QUIC 中继地址不可用时，主机/客户端都走 TCP。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use opendesk::client::{self, ClientConfig, ClientEvent};
use opendesk::config::Store;
use opendesk::host::{self, HostConfig, HostEvent};
use opendesk::{ids, relay};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const ID: &str = "123456789";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
        "opendesk-relay-tcp-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn host_config(id_server: String, relay: String, relay_tcp: String) -> HostConfig {
    HostConfig {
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
        id_server: Some(id_server),
        relay: Some(relay),
        relay_tcp: Some(relay_tcp),
        events: None,
        stop: None,
        sas_tx: None,
    }
}

#[test]
fn tcp_relay_fallback_streams_frames() {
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
    let relay_secret = id_store.relay_secret().unwrap();

    let relay_stop = Arc::new(AtomicBool::new(false));
    let relay_server = relay::start(
        &id_store,
        "127.0.0.1",
        0,
        0,
        relay_secret.clone(),
        16,
        0,
        Arc::clone(&relay_stop),
    )
    .unwrap();
    let relay_tcp = relay_server.tcp_addr.to_string();

    let id_stop = Arc::new(AtomicBool::new(false));
    let id_server = ids::start_server(
        &id_store,
        "127.0.0.1",
        0,
        Arc::clone(&id_stop),
        Some(ids::IdRelay {
            // 故意给一个不可达的 QUIC 地址，强制双方走 TCP
            addr: "127.0.0.1:1".into(),
            tcp_addr: relay_tcp.clone(),
            secret: relay_secret,
        }),
    )
    .unwrap();
    let id_addr = id_server.local_addr.to_string();

    let (host_tx, host_rx) = crossbeam_channel::bounded(32);
    let host_stop = Arc::new(AtomicBool::new(false));
    let mut config = host_config(id_addr.clone(), "127.0.0.1:1".into(), relay_tcp);
    config.events = Some(host_tx);
    config.stop = Some(Arc::clone(&host_stop));
    let host = host::start_with_store(host_store, config).unwrap();

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut relay_ready = false;
    while Instant::now() < deadline {
        if ids::lookup_relay(&id_addr, ID)
            .ok()
            .flatten()
            .is_some_and(|relay| relay.session_id != 0)
        {
            relay_ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    assert!(relay_ready, "主机未在 20 s 内通过 TCP 分配中继会话");

    let (event_tx, event_rx) = crossbeam_channel::bounded(64);
    let (_input_tx, input_rx) = tokio::sync::mpsc::channel(64);
    let client_stop = Arc::new(AtomicBool::new(false));
    let client_config = ClientConfig {
        addr: ID.into(),
        token: TOKEN.into(),
        reset_pin: false,
        audio: false,
        audio_enabled: None,
        relay: true,
        prefer_direct: false,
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

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut connected = false;
    while Instant::now() < deadline && !connected {
        if let Ok(event) = event_rx.recv_timeout(Duration::from_millis(200))
            && matches!(event, ClientEvent::Connected { .. })
        {
            connected = true;
        }
    }
    assert!(connected, "客户端未在 20 s 内通过 TCP 中继连接");

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < 3 && Instant::now() < deadline {
        if let Ok(ClientEvent::Frame(_)) = event_rx.recv_timeout(Duration::from_millis(500)) {
            frames += 1;
        }
    }
    assert!(frames >= 3, "TCP 中继只收到 {frames} 帧");

    let mut host_connected = false;
    while let Ok(event) = host_rx.recv_timeout(Duration::from_millis(200)) {
        if let HostEvent::ClientConnected { peer } = event {
            assert!(
                peer.starts_with("relay-tcp:"),
                "主机应看到 TCP 中继路径，收到 {peer}"
            );
            host_connected = true;
            break;
        }
    }
    assert!(host_connected, "主机未上报 TCP 中继客户端连接");

    client_stop.store(true, Ordering::Relaxed);
    let _ = client_join.join();
    host_stop.store(true, Ordering::Relaxed);
    host.stop();
    let _ = host.join();
    id_stop.store(true, Ordering::Relaxed);
    let _ = id_server.join();
    relay_stop.store(true, Ordering::Relaxed);
    let _ = relay_server.join();
}
