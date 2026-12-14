//! M2/M3 会话层集成测试：真实 QUIC 回环、TLS 指纹、认证与输入回执。

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use opendesk::client::{self, ClientConfig, ClientEvent};
use opendesk::config::{self, Store};
use opendesk::host::{self, AuthLimiter, HostConfig};
use opendesk::protocol::InputEvent;
use opendesk::transport;

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::path::PathBuf::from("target/test-tmp").join(format!(
        "opendesk-quic-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn host_config() -> HostConfig {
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
        id: None,
        id_server: None,
        relay: None,
        relay_tcp: None,
        events: None,
        stop: None,
        sas_tx: None,
    }
}

/// 启动一个 QUIC 主机，返回监听地址与证书指纹。
fn start_host() -> (SocketAddr, [u8; 32]) {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_test_writer()
            .try_init();
    });
    transport::install_crypto_provider();
    let cert_dir = temp_dir("cert");
    let cert = transport::load_or_create_cert(&cert_dir).unwrap();
    let server_config = transport::server_config(&cert).unwrap();
    let fingerprint = cert.fingerprint;

    let (addr_tx, addr_rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let endpoint =
                quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().unwrap()).unwrap();
            addr_tx.send(endpoint.local_addr().unwrap()).unwrap();
            let config = host_config();
            tokio::spawn(async move {
                let _ =
                    host::accept_loop(endpoint, config, TOKEN.to_string(), AuthLimiter::default())
                        .await;
            });
            std::future::pending::<()>().await;
        });
    });

    (addr_rx.recv().unwrap(), fingerprint)
}

struct ClientHandle {
    events: Receiver<ClientEvent>,
    inputs: tokio::sync::mpsc::Sender<InputEvent>,
    stop: Arc<AtomicBool>,
    join: thread::JoinHandle<()>,
}

impl ClientHandle {
    fn start(addr: SocketAddr, store: Store, token: &str) -> Self {
        let (event_tx, event_rx) = crossbeam_channel::bounded(64);
        let (input_tx, input_rx) = tokio::sync::mpsc::channel(64);
        let stop = Arc::new(AtomicBool::new(false));
        let config = ClientConfig {
            addr: addr.to_string(),
            token: token.into(),
            reset_pin: false,
            audio: false,
            audio_enabled: None,
            relay: false,
            prefer_direct: true,
            direct_timeout_ms: 1500,
            relay_timeout_ms: 3000,
            id_server: String::new(),
        };
        let join = client::spawn_with_store(config, store, event_tx, input_rx, Arc::clone(&stop));
        Self {
            events: event_rx,
            inputs: input_tx,
            stop,
            join,
        }
    }

    /// 等待满足条件的事件，返回该事件。
    fn wait_for<F: Fn(&ClientEvent) -> bool>(
        &self,
        timeout: Duration,
        predicate: F,
    ) -> Option<ClientEvent> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(event) = self.events.recv_timeout(Duration::from_millis(200))
                && predicate(&event)
            {
                return Some(event);
            }
        }
        None
    }

    fn shutdown(self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = self.join.join();
    }
}

#[test]
fn connect_streams_frames_and_pins_fingerprint() {
    let (addr, fingerprint) = start_host();
    let dir = temp_dir("ok");
    let store = Store::at(&dir).unwrap();
    let store_check = Store::at(&dir).unwrap();
    let client = ClientHandle::start(addr, store, TOKEN);

    assert!(
        client
            .wait_for(Duration::from_secs(10), |event| matches!(
                event,
                ClientEvent::Connected { .. }
            ))
            .is_some(),
        "未收到 Connected 事件"
    );

    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < 3 && Instant::now() < deadline {
        if let Ok(ClientEvent::Frame(frame)) =
            client.events.recv_timeout(Duration::from_millis(500))
        {
            assert_eq!((frame.width, frame.height), (1280, 720));
            assert_eq!(frame.rgba.len(), 1280 * 720 * 4);
            assert!(frame.jpeg_len > 0);
            frames += 1;
        }
    }
    assert!(frames >= 3, "只收到 {frames} 帧");

    client.shutdown();
    assert_eq!(
        store_check.load_pin(&addr.to_string()).unwrap(),
        Some(fingerprint),
        "客户端应固定主机证书指纹"
    );
}

#[test]
fn rejects_wrong_token() {
    let (addr, _) = start_host();
    let client = ClientHandle::start(addr, Store::at(temp_dir("badtoken")).unwrap(), "ff");
    let event = client.wait_for(Duration::from_secs(10), |event| {
        matches!(event, ClientEvent::Disconnected { .. })
    });
    match event {
        Some(ClientEvent::Disconnected { reason, will_retry }) => {
            assert!(!will_retry, "认证失败不应重试");
            assert!(reason.contains("配对令牌"), "错误信息不明确: {reason}");
        }
        other => panic!("预期 Disconnected，收到 {other:?}"),
    }
    client.shutdown();
}

#[test]
fn rejects_changed_fingerprint_unless_reset() {
    let (addr, _) = start_host();
    let dir = temp_dir("pin");
    let store = Store::at(&dir).unwrap();
    store.store_pin(&addr.to_string(), [9u8; 32]).unwrap();
    let store_check = Store::at(&dir).unwrap();

    let client = ClientHandle::start(addr, store, TOKEN);
    let event = client.wait_for(Duration::from_secs(10), |event| {
        matches!(event, ClientEvent::Disconnected { .. })
    });
    match event {
        Some(ClientEvent::Disconnected { reason, .. }) => {
            assert!(reason.contains("不一致"), "应提示指纹不一致: {reason}");
        }
        other => panic!("预期 Disconnected，收到 {other:?}"),
    }
    client.shutdown();
    assert_eq!(
        store_check.load_pin(&addr.to_string()).unwrap(),
        Some([9u8; 32]),
        "拒绝连接后不应覆盖已固定的指纹"
    );
}

#[test]
fn auth_failures_are_rate_limited() {
    let (addr, _) = start_host();
    for _ in 0..3 {
        let client = ClientHandle::start(addr, Store::at(temp_dir("rl")).unwrap(), "ff");
        assert!(
            client
                .wait_for(Duration::from_secs(5), |event| matches!(
                    event,
                    ClientEvent::Disconnected { .. }
                ))
                .is_some(),
            "认证失败未返回 Disconnected"
        );
        client.shutdown();
    }

    // 第四次即使令牌正确也会被限速拒绝
    let client = ClientHandle::start(addr, Store::at(temp_dir("rl-ok")).unwrap(), TOKEN);
    let event = client.wait_for(Duration::from_secs(5), |event| {
        matches!(event, ClientEvent::Disconnected { .. })
    });
    match event {
        Some(ClientEvent::Disconnected { reason, .. }) => {
            assert!(reason.contains("60"), "应提示限速窗口，实际: {reason}");
        }
        other => panic!("预期 Disconnected，收到 {other:?}"),
    }
    client.shutdown();
}

#[test]
fn inputs_are_applied_and_acked() {
    let (addr, _) = start_host();
    let client = ClientHandle::start(addr, Store::at(temp_dir("input")).unwrap(), TOKEN);
    assert!(
        client
            .wait_for(Duration::from_secs(10), |event| matches!(
                event,
                ClientEvent::Connected { .. }
            ))
            .is_some(),
        "未收到 Connected 事件"
    );

    for i in 0..10 {
        let _ = client.inputs.try_send(InputEvent::MouseMove {
            x: 0.05 * i as f32,
            y: 0.5,
        });
        thread::sleep(Duration::from_millis(40));
    }

    let mut observed = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(ClientEvent::Stats {
            input_samples,
            input_p95_ms,
            ..
        }) = client.events.recv_timeout(Duration::from_millis(500))
            && input_samples >= 1
        {
            observed = Some((input_samples, input_p95_ms));
            break;
        }
    }
    let (samples, p95) = observed.expect("未收到输入延迟样本（主机未回带 last_input_seq）");
    assert!(p95 < 150.0, "输入延迟 p95 {p95} ms 超过 150 ms");
    assert!(samples >= 1);
    client.shutdown();
}

#[test]
fn second_client_gets_busy() {
    let (addr, _) = start_host();
    let first = ClientHandle::start(addr, Store::at(temp_dir("busy1")).unwrap(), TOKEN);
    assert!(
        first
            .wait_for(Duration::from_secs(10), |event| matches!(
                event,
                ClientEvent::Connected { .. }
            ))
            .is_some(),
        "第一个客户端未连接成功"
    );
    // 让第一个会话进入串流（收到至少一帧）
    let _ = first.events.recv_timeout(Duration::from_secs(5));

    let second = ClientHandle::start(addr, Store::at(temp_dir("busy2")).unwrap(), TOKEN);
    let event = second.wait_for(Duration::from_secs(10), |event| {
        matches!(event, ClientEvent::Disconnected { .. })
    });
    match event {
        Some(ClientEvent::Disconnected { reason, will_retry }) => {
            assert!(!will_retry, "Busy 不应触发重试");
            assert!(
                reason.contains("Busy") || reason.contains("会话"),
                "应返回 Busy，实际: {reason}"
            );
        }
        other => panic!("预期 Disconnected(Busy)，收到 {other:?}"),
    }
    second.shutdown();
    first.shutdown();
}

#[test]
fn hex_and_pin_store_are_consistent() {
    let dir = temp_dir("hex");
    let store = Store::at(&dir).unwrap();
    let addr = "127.0.0.1:1234";
    let fingerprint = [3u8; 32];
    store.store_pin(addr, fingerprint).unwrap();
    assert_eq!(store.load_pin(addr).unwrap(), Some(fingerprint));
    assert_eq!(
        config::hex_encode(&fingerprint),
        "0303030303030303030303030303030303030303030303030303030303030303"
    );
}
