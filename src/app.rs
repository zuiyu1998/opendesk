//! Bevy 预览窗口：本机回环（M1）与远程客户端（M2/M3）两种模式共用画面显示。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use bevy::asset::RenderAssetUsages;
use bevy::input::mouse::AccumulatedMouseScroll;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::text::FontSize;
use bevy::ui::Display;
use bevy::window::{MonitorSelection, PrimaryWindow, WindowMode};
use crossbeam_channel::{Receiver, bounded};

use crate::capture::{self, SourceKind};
use crate::client::{self, ClientConfig, ClientEvent};
use crate::decode::DecodedFrame;
use crate::pipeline::{self, PipelineConfig, PipelineStats};
use crate::protocol::{InputEvent, Key, MouseButton as ProtoMouseButton};
use tokio::sync::mpsc::Sender as InputSender;

#[derive(Component)]
struct VideoSprite;

#[derive(Component)]
struct OverlayText;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Local,
    Client,
}

/// 最近一帧的统计快照，供叠加层显示。
#[derive(Clone, Copy, Default)]
struct Snapshot {
    width: u32,
    height: u32,
    jpeg_kb: f32,
    capture_ms: f32,
    encode_ms: f32,
    decode_ms: f32,
    latency_ms: f32,
    dropped: u64,
    mbps: f32,
    rtt_ms: f32,
    input_p50_ms: f32,
    input_p95_ms: f32,
    input_samples: u32,
}

struct FpsCounter {
    frames: u32,
    window_start: Instant,
    fps: f32,
}

impl FpsCounter {
    fn new() -> Self {
        Self {
            frames: 0,
            window_start: Instant::now(),
            fps: 0.0,
        }
    }

    fn tick(&mut self) {
        self.frames += 1;
        let elapsed = self.window_start.elapsed().as_secs_f32();
        if elapsed >= 1.0 {
            self.fps = self.frames as f32 / elapsed;
            self.frames = 0;
            self.window_start = Instant::now();
        }
    }

    fn set(&mut self, fps: f32) {
        if fps > 0.0 {
            self.fps = fps;
        }
    }
}

#[derive(Resource)]
struct ViewState {
    texture: Option<Handle<Image>>,
    size: (u32, u32),
    /// 画面在窗口中的缩放与左上角偏移（逻辑像素）
    scale: f32,
    origin: Vec2,
    overlay: bool,
    mode: Mode,
    fps: FpsCounter,
    snapshot: Snapshot,
    status: String,
    focused: bool,
}

impl ViewState {
    fn new(mode: Mode) -> Self {
        Self {
            texture: None,
            size: (0, 0),
            scale: 1.0,
            origin: Vec2::ZERO,
            overlay: true,
            mode,
            fps: FpsCounter::new(),
            snapshot: Snapshot::default(),
            status: String::new(),
            focused: true,
        }
    }

    /// 窗口坐标 → 远程画面归一化坐标；落在黑边上时返回 `None`。
    fn normalize(&self, pos: Vec2) -> Option<(f32, f32)> {
        let (width, height) = self.size;
        if width == 0 || height == 0 || self.scale <= 0.0 {
            return None;
        }
        let x = (pos.x - self.origin.x) / (width as f32 * self.scale);
        let y = (pos.y - self.origin.y) / (height as f32 * self.scale);
        if !(0.0..=1.0).contains(&x) || !(0.0..=1.0).contains(&y) {
            return None;
        }
        Some((x, y))
    }
}

#[derive(Resource)]
struct LocalFeed {
    frames: Receiver<DecodedFrame>,
    stats: Arc<PipelineStats>,
}

#[derive(Resource)]
struct ClientFeed {
    events: Receiver<ClientEvent>,
    inputs: InputSender<InputEvent>,
    stop: Arc<AtomicBool>,
    config: ClientConfig,
    running: bool,
}

/// M1：本机画面回环。
pub fn run_local(kind: SourceKind, config: PipelineConfig) -> anyhow::Result<()> {
    let pipeline = pipeline::spawn(capture::open(kind, config.max_width)?, config);

    App::new()
        .insert_resource(ClearColor(Color::BLACK))
        .insert_resource(ViewState::new(Mode::Local))
        .insert_resource(LocalFeed {
            frames: pipeline.frames,
            stats: pipeline.stats,
        })
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "opendesk — M1 本机画面回环".into(),
                resolution: (1280, 720).into(),
                ..default()
            }),
            ..default()
        }))
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                poll_local_frames,
                fit_video,
                update_overlay,
                handle_common_shortcuts,
            ),
        )
        .run();

    Ok(())
}

/// M2/M3：连接远程主机并显示画面、转发输入。
pub fn run_client(config: ClientConfig) -> anyhow::Result<()> {
    let (events, inputs, stop) = start_client_thread(&config);

    App::new()
        .insert_resource(ClearColor(Color::BLACK))
        .insert_resource(ViewState::new(Mode::Client))
        .insert_resource(ClientFeed {
            events,
            inputs,
            stop,
            config,
            running: true,
        })
        .add_plugins(DefaultPlugins.set(WindowPlugin {
            primary_window: Some(Window {
                title: "opendesk — M2 远程桌面".into(),
                resolution: (1280, 720).into(),
                ..default()
            }),
            ..default()
        }))
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                poll_client_events,
                fit_video,
                handle_client_input,
                update_overlay,
                handle_common_shortcuts,
                handle_client_shortcuts,
            ),
        )
        .run();

    Ok(())
}

fn start_client_thread(
    config: &ClientConfig,
) -> (
    Receiver<ClientEvent>,
    InputSender<InputEvent>,
    Arc<AtomicBool>,
) {
    let (event_tx, event_rx) = bounded(32);
    let (input_tx, input_rx) = tokio::sync::mpsc::channel(256);
    let stop = Arc::new(AtomicBool::new(false));
    client::spawn(config.clone(), event_tx, input_rx, Arc::clone(&stop));
    (event_rx, input_tx, stop)
}

fn setup(mut commands: Commands, mut images: ResMut<Assets<Image>>) {
    commands.spawn(Camera2d);

    // 占位纹理，第一帧到达时替换为真实尺寸
    let placeholder = Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![0, 0, 0, 255],
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );

    commands.spawn((VideoSprite, Sprite::from_image(images.add(placeholder))));

    commands.spawn((
        OverlayText,
        Text::new("waiting for frames..."),
        TextFont {
            // 默认字体不含 CJK 字形，UI 文本保持 ASCII，避免出现方块
            font_size: FontSize::Px(16.0),
            ..default()
        },
        TextColor(Color::WHITE),
        Node {
            position_type: PositionType::Absolute,
            top: Val::Px(8.0),
            left: Val::Px(8.0),
            padding: UiRect::all(Val::Px(6.0)),
            ..default()
        },
        BackgroundColor(Color::srgba(0.0, 0.0, 0.0, 0.6)),
    ));
}

/// 取出最新解码帧；尺寸变化时重建纹理，否则就地覆盖数据。
fn apply_frame(
    view: &mut ViewState,
    frame: DecodedFrame,
    images: &mut Assets<Image>,
    sprites: &mut Query<&mut Sprite, With<VideoSprite>>,
) {
    view.fps.tick();

    let resized = view.texture.is_none() || view.size != (frame.width, frame.height);
    if resized {
        let image = Image::new(
            Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            frame.rgba,
            TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::default(),
        );
        let handle = images.add(image);
        if let Ok(mut sprite) = sprites.single_mut() {
            sprite.image = handle.clone();
        }
        view.texture = Some(handle);
        view.size = (frame.width, frame.height);
    } else if let Some(handle) = view.texture.as_ref()
        && let Some(mut image) = images.get_mut(handle)
        && let Some(data) = image.data.as_mut()
    {
        data.copy_from_slice(&frame.rgba);
    }

    view.snapshot.width = frame.width;
    view.snapshot.height = frame.height;
    view.snapshot.jpeg_kb = frame.jpeg_len as f32 / 1024.0;
    view.snapshot.capture_ms = frame.capture_ms;
    view.snapshot.encode_ms = frame.encode_ms;
    view.snapshot.decode_ms = frame.decode_ms;
    view.snapshot.latency_ms = frame.latency_ms;
}

fn poll_local_frames(
    mut view: ResMut<ViewState>,
    feed: Res<LocalFeed>,
    mut images: ResMut<Assets<Image>>,
    mut sprites: Query<&mut Sprite, With<VideoSprite>>,
) {
    let mut latest: Option<DecodedFrame> = None;
    while let Ok(frame) = feed.frames.try_recv() {
        latest = Some(frame);
    }
    if let Some(frame) = latest {
        apply_frame(&mut view, frame, &mut images, &mut sprites);
        view.snapshot.dropped = feed.stats.dropped();
    }
}

fn poll_client_events(
    mut view: ResMut<ViewState>,
    mut feed: ResMut<ClientFeed>,
    mut images: ResMut<Assets<Image>>,
    mut sprites: Query<&mut Sprite, With<VideoSprite>>,
) {
    while let Ok(event) = feed.events.try_recv() {
        match event {
            ClientEvent::Connecting { attempt } => {
                feed.running = true;
                view.status = format!("connecting... (attempt {})", attempt + 1);
            }
            ClientEvent::Connected { .. } => {
                feed.running = true;
                view.status = "connected".into();
            }
            ClientEvent::Frame(frame) => {
                apply_frame(&mut view, *frame, &mut images, &mut sprites);
            }
            ClientEvent::Stats {
                fps,
                mbps,
                rtt_ms,
                decode_ms,
                input_p50_ms,
                input_p95_ms,
                input_samples,
            } => {
                view.fps.set(fps);
                view.snapshot.mbps = mbps;
                view.snapshot.rtt_ms = rtt_ms;
                view.snapshot.input_p50_ms = input_p50_ms;
                view.snapshot.input_p95_ms = input_p95_ms;
                view.snapshot.input_samples = input_samples;
                if decode_ms > 0.0 {
                    view.snapshot.decode_ms = decode_ms;
                }
            }
            ClientEvent::Disconnected { reason, will_retry } => {
                feed.running = will_retry;
                view.status = if will_retry {
                    format!("reconnecting: {reason}")
                } else {
                    format!("disconnected: {reason}  (R to reconnect)")
                };
            }
        }
    }
}

/// 把本地键鼠事件转成协议输入事件并上行（M3）。
fn handle_client_input(
    view: Res<ViewState>,
    feed: Res<ClientFeed>,
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Res<ButtonInput<MouseButton>>,
    scroll: Res<AccumulatedMouseScroll>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    if view.mode != Mode::Client {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let cursor = window.cursor_position();
    let normalized = cursor.and_then(|pos| view.normalize(pos));

    // 失焦时释放主机按键，避免「按键卡住」
    if view.focused && !window.focused {
        let _ = feed.inputs.try_send(InputEvent::ReleaseAll);
    }

    if let Some((x, y)) = normalized {
        let _ = feed.inputs.try_send(InputEvent::MouseMove { x, y });

        for (local, remote) in [
            (MouseButton::Left, ProtoMouseButton::Left),
            (MouseButton::Right, ProtoMouseButton::Right),
            (MouseButton::Middle, ProtoMouseButton::Middle),
            (MouseButton::Back, ProtoMouseButton::Back),
            (MouseButton::Forward, ProtoMouseButton::Forward),
        ] {
            if buttons.just_pressed(local) {
                let _ = feed.inputs.try_send(InputEvent::MouseButton {
                    button: remote,
                    pressed: true,
                    x,
                    y,
                });
            }
            if buttons.just_released(local) {
                let _ = feed.inputs.try_send(InputEvent::MouseButton {
                    button: remote,
                    pressed: false,
                    x,
                    y,
                });
            }
        }
    }

    let delta = scroll.delta;
    if delta.x != 0.0 || delta.y != 0.0 {
        let _ = feed.inputs.try_send(InputEvent::Wheel {
            dx: delta.x,
            dy: delta.y,
        });
    }

    for code in keys.get_just_pressed() {
        if let Some(key) = map_key(*code) {
            let _ = feed.inputs.try_send(InputEvent::Key { key, pressed: true });
        }
    }
    for code in keys.get_just_released() {
        if let Some(key) = map_key(*code) {
            let _ = feed.inputs.try_send(InputEvent::Key {
                key,
                pressed: false,
            });
        }
    }
}

/// Bevy `KeyCode` → 协议 `Key`；未覆盖的键忽略。
fn map_key(code: KeyCode) -> Option<Key> {
    let key = match code {
        KeyCode::KeyA => Key::A,
        KeyCode::KeyB => Key::B,
        KeyCode::KeyC => Key::C,
        KeyCode::KeyD => Key::D,
        KeyCode::KeyE => Key::E,
        KeyCode::KeyF => Key::F,
        KeyCode::KeyG => Key::G,
        KeyCode::KeyH => Key::H,
        KeyCode::KeyI => Key::I,
        KeyCode::KeyJ => Key::J,
        KeyCode::KeyK => Key::K,
        KeyCode::KeyL => Key::L,
        KeyCode::KeyM => Key::M,
        KeyCode::KeyN => Key::N,
        KeyCode::KeyO => Key::O,
        KeyCode::KeyP => Key::P,
        KeyCode::KeyQ => Key::Q,
        KeyCode::KeyR => Key::R,
        KeyCode::KeyS => Key::S,
        KeyCode::KeyT => Key::T,
        KeyCode::KeyU => Key::U,
        KeyCode::KeyV => Key::V,
        KeyCode::KeyW => Key::W,
        KeyCode::KeyX => Key::X,
        KeyCode::KeyY => Key::Y,
        KeyCode::KeyZ => Key::Z,
        KeyCode::Digit0 => Key::Digit0,
        KeyCode::Digit1 => Key::Digit1,
        KeyCode::Digit2 => Key::Digit2,
        KeyCode::Digit3 => Key::Digit3,
        KeyCode::Digit4 => Key::Digit4,
        KeyCode::Digit5 => Key::Digit5,
        KeyCode::Digit6 => Key::Digit6,
        KeyCode::Digit7 => Key::Digit7,
        KeyCode::Digit8 => Key::Digit8,
        KeyCode::Digit9 => Key::Digit9,
        KeyCode::F1 => Key::F1,
        KeyCode::F2 => Key::F2,
        KeyCode::F3 => Key::F3,
        KeyCode::F4 => Key::F4,
        KeyCode::F5 => Key::F5,
        KeyCode::F6 => Key::F6,
        KeyCode::F7 => Key::F7,
        KeyCode::F8 => Key::F8,
        KeyCode::F9 => Key::F9,
        KeyCode::F10 => Key::F10,
        KeyCode::F11 => Key::F11,
        KeyCode::F12 => Key::F12,
        KeyCode::Escape => Key::Escape,
        KeyCode::Tab => Key::Tab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Enter => Key::Enter,
        KeyCode::Space => Key::Space,
        KeyCode::ShiftLeft => Key::ShiftLeft,
        KeyCode::ShiftRight => Key::ShiftRight,
        KeyCode::ControlLeft => Key::ControlLeft,
        KeyCode::ControlRight => Key::ControlRight,
        KeyCode::AltLeft => Key::AltLeft,
        KeyCode::AltRight => Key::AltRight,
        KeyCode::SuperLeft => Key::MetaLeft,
        KeyCode::SuperRight => Key::MetaRight,
        KeyCode::ArrowUp => Key::ArrowUp,
        KeyCode::ArrowDown => Key::ArrowDown,
        KeyCode::ArrowLeft => Key::ArrowLeft,
        KeyCode::ArrowRight => Key::ArrowRight,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Insert => Key::Insert,
        KeyCode::Delete => Key::Delete,
        KeyCode::CapsLock => Key::CapsLock,
        KeyCode::Minus => Key::Minus,
        KeyCode::Equal => Key::Equal,
        KeyCode::BracketLeft => Key::BracketLeft,
        KeyCode::BracketRight => Key::BracketRight,
        KeyCode::Backslash => Key::Backslash,
        KeyCode::Semicolon => Key::Semicolon,
        KeyCode::Quote => Key::Quote,
        KeyCode::Comma => Key::Comma,
        KeyCode::Period => Key::Period,
        KeyCode::Slash => Key::Slash,
        KeyCode::Backquote => Key::Backquote,
        KeyCode::PrintScreen => Key::PrintScreen,
        KeyCode::ScrollLock => Key::ScrollLock,
        KeyCode::Pause => Key::Pause,
        _ => return None,
    };
    Some(key)
}

/// 等比缩放到窗口，居中留黑边，并记录坐标映射（对应 docs/mvp.md AC-3/AC-4）。
fn fit_video(
    mut view: ResMut<ViewState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut sprites: Query<&mut Transform, With<VideoSprite>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    view.focused = window.focused;
    let (width, height) = view.size;
    if width == 0 || height == 0 {
        return;
    }
    let scale = (window.width() / width as f32).min(window.height() / height as f32);
    let origin = Vec2::new(
        (window.width() - width as f32 * scale) / 2.0,
        (window.height() - height as f32 * scale) / 2.0,
    );
    view.scale = scale;
    view.origin = origin;
    if let Ok(mut transform) = sprites.single_mut() {
        transform.scale = Vec3::splat(scale);
        transform.translation = Vec3::ZERO;
    }
}

fn update_overlay(
    view: Res<ViewState>,
    mut query: Query<(&mut Text, &mut Node), With<OverlayText>>,
) {
    let Ok((mut text, mut node)) = query.single_mut() else {
        return;
    };
    node.display = if view.overlay {
        Display::Flex
    } else {
        Display::None
    };
    if !view.overlay {
        return;
    }
    let s = view.snapshot;
    text.0 = match view.mode {
        Mode::Local => format!(
            "opendesk M1 loopback  |  {:.1} fps  |  {}x{}  |  JPEG {:.0} KB\ncapture {:.1} ms   encode {:.1} ms   decode {:.1} ms   glass {:.1} ms   dropped {}",
            view.fps.fps,
            s.width,
            s.height,
            s.jpeg_kb,
            s.capture_ms,
            s.encode_ms,
            s.decode_ms,
            s.latency_ms,
            s.dropped
        ),
        Mode::Client => format!(
            "opendesk M2 remote  |  {:.1} fps  |  {}x{}  |  {:.1} Mbps  |  rtt {:.1} ms  |  decode {:.1} ms\ninput p50 {:.1} ms   p95 {:.1} ms   ({} samples)   {}",
            view.fps.fps,
            s.width,
            s.height,
            s.mbps,
            s.rtt_ms,
            s.decode_ms,
            s.input_p50_ms,
            s.input_p95_ms,
            s.input_samples,
            view.status
        ),
    };
}

fn handle_common_shortcuts(
    keys: Res<ButtonInput<KeyCode>>,
    mut view: ResMut<ViewState>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
) {
    if keys.just_pressed(KeyCode::F3) {
        view.overlay = !view.overlay;
    }
    if keys.just_pressed(KeyCode::F11)
        && let Ok(mut window) = windows.single_mut()
    {
        window.mode = match window.mode {
            WindowMode::Windowed => WindowMode::BorderlessFullscreen(MonitorSelection::Primary),
            _ => WindowMode::Windowed,
        };
    }
}

fn handle_client_shortcuts(
    keys: Res<ButtonInput<KeyCode>>,
    mut view: ResMut<ViewState>,
    mut feed: ResMut<ClientFeed>,
) {
    if keys.just_pressed(KeyCode::F12) {
        // 先释放主机端按键，再通知会话线程停止
        let _ = feed.inputs.try_send(InputEvent::ReleaseAll);
        feed.stop.store(true, Ordering::Relaxed);
        view.status = "disconnecting...".into();
    }
    if keys.just_pressed(KeyCode::KeyR) && !feed.running {
        let (events, inputs, stop) = start_client_thread(&feed.config);
        feed.events = events;
        feed.inputs = inputs;
        feed.stop = stop;
        feed.running = true;
        view.status = "reconnecting...".into();
    }
}
