//! M2 会话层集成测试：真实 TCP 回环、认证、TOFU 与帧传输。

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread;
use std::time::{Duration, Instant};

use opendesk::client::{self, ClientConfig, ClientEvent, ConnectError};
use opendesk::config::{self, Store};
use opendesk::host::{self, AuthLimiter, HostConfig};
use opendesk::protocol::InputEvent;
use opendesk::protocol::{self, ClientMsg, ErrorCode, PROTOCOL_VERSION, ServerMsg};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const SERVER_ID: [u8; 32] = [3u8; 32];

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "opendesk-m2-{name}-{}-{}",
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
    }
}

/// 启动一个只接受单次连接的主机线程。
fn start_host(config: HostConfig) -> (SocketAddr, thread::JoinHandle<anyhow::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept()?;
        host::serve_connection(stream, &config, TOKEN, SERVER_ID, &AuthLimiter::default())
    });
    (addr, handle)
}

fn client_config(addr: SocketAddr, token: &str) -> ClientConfig {
    ClientConfig {
        addr: addr.to_string(),
        token: token.into(),
        reset_pin: false,
    }
}

fn recv_until<F: Fn(&ClientEvent) -> bool>(
    rx: &crossbeam_channel::Receiver<ClientEvent>,
    timeout: Duration,
    predicate: F,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(event) if predicate(&event) => return true,
            Ok(_) => {}
            Err(_) => {}
        }
    }
    false
}

#[test]
fn connect_streams_frames_and_pins_identity() {
    let (addr, host_handle) = start_host(host_config());
    let dir = temp_dir("ok");
    let store = Arc::new(Store::at(&dir).unwrap());
    let (tx, rx) = crossbeam_channel::unbounded();
    let (_input_tx, input_rx) = crossbeam_channel::unbounded::<InputEvent>();
    let stop = Arc::new(AtomicBool::new(false));

    let client_handle = {
        let config = client_config(addr, TOKEN);
        let stop = Arc::clone(&stop);
        let store = Arc::clone(&store);
        thread::spawn(move || client::connect_once(&config, &store, &tx, &input_rx, &stop))
    };

    // 收到 Connected 后应至少收到 3 帧完整画面
    assert!(
        recv_until(&rx, Duration::from_secs(10), |event| matches!(
            event,
            ClientEvent::Connected { .. }
        )),
        "未收到 Connected 事件"
    );
    let mut frames = 0u32;
    let deadline = Instant::now() + Duration::from_secs(10);
    while frames < 3 && Instant::now() < deadline {
        if let Ok(ClientEvent::Frame(frame)) = rx.recv_timeout(Duration::from_millis(500)) {
            assert_eq!((frame.width, frame.height), (1280, 720));
            assert_eq!(frame.rgba.len(), 1280 * 720 * 4);
            assert!(frame.jpeg_len > 0);
            frames += 1;
        }
    }
    assert!(frames >= 3, "只收到 {frames} 帧");

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let result = client_handle.join().unwrap();
    assert!(result.is_ok(), "客户端异常退出: {result:?}");
    let host_result = host_handle.join().unwrap();
    assert!(host_result.is_ok(), "主机异常退出: {host_result:?}");

    assert_eq!(
        store.load_pin(&addr.to_string()).unwrap(),
        Some(SERVER_ID),
        "客户端应固定主机身份"
    );
}

#[test]
fn rejects_wrong_token() {
    let (addr, host_handle) = start_host(host_config());
    let dir = temp_dir("badtoken");
    let store = Store::at(&dir).unwrap();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let (_input_tx, input_rx) = crossbeam_channel::unbounded::<InputEvent>();
    let stop = Arc::new(AtomicBool::new(false));

    let err = client::connect_once(
        &client_config(addr, "ffffffffffffffffffffffffffffffff"),
        &store,
        &tx,
        &input_rx,
        &stop,
    )
    .unwrap_err();
    match err {
        ConnectError::Fatal(message) => {
            assert!(message.contains("配对令牌"), "错误信息不明确: {message}")
        }
        ConnectError::Retry(message) => panic!("令牌错误不应重试: {message}"),
    }
    // 主机侧应因认证失败结束会话
    let _ = host_handle.join();
    assert!(
        store.load_pin(&addr.to_string()).unwrap().is_none(),
        "认证失败不应固定身份"
    );
}

#[test]
fn rejects_changed_identity_unless_reset() {
    let (addr, host_handle) = start_host(host_config());
    let dir = temp_dir("pin");
    let store = Store::at(&dir).unwrap();
    store.store_pin(&addr.to_string(), [9u8; 32]).unwrap();

    let (tx, _rx) = crossbeam_channel::unbounded();
    let (_input_tx, input_rx) = crossbeam_channel::unbounded::<InputEvent>();
    let stop = Arc::new(AtomicBool::new(false));
    let err = client::connect_once(&client_config(addr, TOKEN), &store, &tx, &input_rx, &stop)
        .unwrap_err();
    match err {
        ConnectError::Fatal(message) => {
            assert!(message.contains("不一致"), "应提示身份不一致: {message}")
        }
        ConnectError::Retry(message) => panic!("身份不一致不应重试: {message}"),
    }
    let _ = host_handle.join();
    // 记录保持不变
    assert_eq!(store.load_pin(&addr.to_string()).unwrap(), Some([9u8; 32]));
}

#[test]
fn rejects_version_mismatch() {
    let (addr, host_handle) = start_host(host_config());
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let hello = ClientMsg::Hello {
        version: PROTOCOL_VERSION + 1,
        token: TOKEN.into(),
    };
    protocol::write_message(&mut stream, &protocol::encode_client(&hello)).unwrap();

    let payload = protocol::read_message(&mut stream).unwrap();
    match protocol::decode_server(&payload).unwrap() {
        ServerMsg::Error { code, .. } => assert_eq!(code, ErrorCode::VersionMismatch),
        other => panic!("预期 Error，收到 {other:?}"),
    }
    let _ = host_handle.join();
}

#[test]
fn auth_failures_are_rate_limited() {
    let listener = Arc::new(TcpListener::bind("127.0.0.1:0").unwrap());
    let addr = listener.local_addr().unwrap();
    let limiter = AuthLimiter::default();

    let attempt = |token: &str, limiter: AuthLimiter| {
        let cfg = host_config();
        let listener = Arc::clone(&listener);
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept()?;
            host::serve_connection(stream, &cfg, TOKEN, SERVER_ID, &limiter)
        });
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let hello = ClientMsg::Hello {
            version: PROTOCOL_VERSION,
            token: token.into(),
        };
        protocol::write_message(&mut stream, &protocol::encode_client(&hello)).unwrap();
        let payload = protocol::read_message(&mut stream).unwrap();
        let message = match protocol::decode_server(&payload).unwrap() {
            ServerMsg::Error { code, message } => {
                assert_eq!(code, ErrorCode::Unauthorized);
                message
            }
            other => panic!("预期 Error，收到 {other:?}"),
        };
        let _ = server.join().unwrap();
        message
    };

    // 前三次失败只返回令牌错误
    for _ in 0..3 {
        let message = attempt("ff", limiter.clone());
        assert!(message.contains("配对令牌"), "首次失败信息: {message}");
    }
    // 第四次即使令牌正确也会被限速拒绝
    let message = attempt(TOKEN, limiter);
    assert!(message.contains("60"), "应提示限速窗口，实际: {message}");
}

#[test]
fn inputs_are_applied_and_acked() {
    let (addr, host_handle) = start_host(host_config());
    let dir = temp_dir("input");
    let store = Arc::new(Store::at(&dir).unwrap());
    let (tx, rx) = crossbeam_channel::unbounded();
    let (input_tx, input_rx) = crossbeam_channel::unbounded::<InputEvent>();
    let stop = Arc::new(AtomicBool::new(false));

    let client_handle = {
        let config = client_config(addr, TOKEN);
        let stop = Arc::clone(&stop);
        let store = Arc::clone(&store);
        thread::spawn(move || client::connect_once(&config, &store, &tx, &input_rx, &stop))
    };

    assert!(
        recv_until(&rx, Duration::from_secs(10), |event| matches!(
            event,
            ClientEvent::Connected { .. }
        )),
        "未收到 Connected 事件"
    );

    // 持续发送鼠标移动，主机在每帧 FrameBegin 中回带已应用的序号
    for i in 0..10 {
        input_tx
            .send(InputEvent::MouseMove {
                x: 0.1 * i as f32,
                y: 0.5,
            })
            .unwrap();
        thread::sleep(Duration::from_millis(40));
    }

    let mut observed = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(ClientEvent::Stats {
            input_samples,
            input_p95_ms,
            ..
        }) = rx.recv_timeout(Duration::from_millis(500))
            && input_samples >= 1
        {
            observed = Some((input_samples, input_p95_ms));
            break;
        }
    }
    let (samples, p95) = observed.expect("未收到输入延迟样本（主机未回带 last_input_seq）");
    assert!(p95 < 150.0, "输入延迟 p95 {p95} ms 超过 150 ms");
    assert!(samples >= 1);

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let result = client_handle.join().unwrap();
    assert!(result.is_ok(), "客户端异常退出: {result:?}");
    let _ = host_handle.join();
}

#[test]
fn hex_and_pin_store_are_consistent() {
    let dir = temp_dir("hex");
    let store = Store::at(&dir).unwrap();
    let addr = "127.0.0.1:1234";
    store.store_pin(addr, SERVER_ID).unwrap();
    assert_eq!(store.load_pin(addr).unwrap(), Some(SERVER_ID));
    assert_eq!(
        config::hex_encode(&SERVER_ID),
        "0303030303030303030303030303030303030303030303030303030303030303"
    );
}
