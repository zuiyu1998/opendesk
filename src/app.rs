//! Bevy 窗口：0.0.1 的「二合一启动器」与远程画面。
//!
//! - [`run_launcher`]：无参数启动时的主页。左侧是「本机作为主机」（显示 ID / 令牌 /
//!   共享状态，可开始/停止共享、复制 ID 与令牌）；右侧是「连接远程」（输入 6–12 位 ID
//!   或 `ip:port` 与令牌后连接）。连接成功即切到全屏远程画面，F12 返回主页。
//! - [`run_client`]：CLI `opendesk connect` 直接进入远程画面（与旧版行为一致）。
//! - [`run_local`]：CLI `opendesk local` 的本机画面回环（M1）。
//!
//! Bevy 0.20 没有内建文本框，输入通过 `KeyboardInput` 的 `text` 字段自行处理；
//! 剪贴板粘贴（Ctrl+V）走 `crate::clipboard`（Windows API）。UI 字体优先使用系统
//! 字体（微软雅黑 → Segoe UI → Bevy 内嵌字体），因此可以显示中文状态信息。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use bevy::app::AppExit;
use bevy::asset::RenderAssetUsages;
use bevy::input::mouse::AccumulatedMouseScroll;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::text::{FontSize, FontSource, LineBreak, TextLayout};
use bevy::ui::Display;
use bevy::window::{MonitorSelection, PrimaryWindow, WindowMode};
use bevy_text_edit::{CursorPosition, TextEditFocus, TextEditPluginAnyState, TextEditable};
use crossbeam_channel::{Receiver, bounded};

use crate::capture::{self, SourceKind};
use crate::client::{self, ClientConfig, ClientEvent};
use crate::clipboard;
use crate::decode::DecodedFrame;
use crate::host::{self, HostConfig, HostEvent, HostHandle};
use crate::pipeline::{self, PipelineConfig, PipelineStats};
use crate::protocol::{InputEvent, Key, MouseButton as ProtoMouseButton};
use tokio::sync::mpsc::Sender as InputSender;

#[derive(Component)]
struct VideoSprite;

#[derive(Component)]
struct OverlayText;

#[derive(Component)]
struct LauncherRoot;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Local,
    Client,
}

/// 在启动器主页与远程画面之间切换。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Launcher,
    Remote,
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
    audio_fps: f32,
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
    /// 实际连接路径（direct/relay），由 ClientEvent::Connected 更新
    path: String,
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
            path: String::from("direct"),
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
    /// 运行时远程音频（播放）开关，与会话线程共享
    audio_enabled: Arc<AtomicBool>,
    config: ClientConfig,
    /// 会话线程仍在运行（或正在重连）
    running: bool,
    /// 有活动会话（连接中/已连接），用于按钮与 F12
    active: bool,
}

impl ClientFeed {
    fn idle(config: ClientConfig) -> Self {
        let (event_tx, event_rx) = bounded(1);
        drop(event_tx);
        let (input_tx, _input_rx) = tokio::sync::mpsc::channel(1);
        let audio_enabled = Arc::new(AtomicBool::new(config.audio));
        Self {
            events: event_rx,
            inputs: input_tx,
            stop: Arc::new(AtomicBool::new(false)),
            audio_enabled,
            config,
            running: false,
            active: false,
        }
    }
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum UiPart {
    LeftPanel,
    RightPanel,
    Title,
    LeftHeader,
    RightHeader,
    HostId,
    HostToken,
    HostStatus,
    HostButton,
    HostAudioButton,
    CopyId,
    CopyToken,
    Address,
    Token,
    ConnectButton,
    ClientAudioButton,
    ClientStatus,
    Notice,
    Help,
}

struct RunningHost {
    handle: HostHandle,
    events: Receiver<HostEvent>,
    peer: Option<String>,
    id_registered: bool,
    audio_error: Option<String>,
}

#[derive(Resource)]
struct Ui {
    screen: Screen,
    /// 是否由 GUI 启动器启动（CLI 直连时 F12 不返回主页）
    launcher: bool,
    id: String,
    token: String,
    id_server: String,
    /// 本机共享音频的默认/当前状态
    audio_capture: bool,
    /// 远程播放音频的默认/当前状态
    audio_playback: bool,
    host_template: HostConfig,
    host: Option<RunningHost>,
    /// 启动时填入连接输入框的初始值（之后由 `bevy_text_edit` 管理文本）
    prefill_addr: String,
    prefill_token: String,
    notice: String,
    notice_error: bool,
    client_status: String,
}

impl Ui {
    fn new(options: LauncherOptions) -> Self {
        let client_template = options.client;
        Self {
            screen: Screen::Launcher,
            launcher: true,
            id: options.id,
            token: options.token,
            id_server: options.id_server,
            audio_capture: options.audio,
            audio_playback: options.audio,
            host_template: options.host,
            host: None,
            prefill_addr: client_template.addr.clone(),
            prefill_token: client_template.token.clone(),
            notice: String::new(),
            notice_error: false,
            client_status: String::from("输入远程 ID 或 ip:port，按 Enter 连接。"),
        }
    }

    fn cli(client: ClientConfig) -> Self {
        Self {
            screen: Screen::Remote,
            launcher: false,
            id: String::new(),
            token: String::new(),
            id_server: client.id_server.clone(),
            audio_capture: client.audio,
            audio_playback: client.audio,
            host_template: HostConfig::default(),
            host: None,
            prefill_addr: client.addr.clone(),
            prefill_token: client.token.clone(),
            notice: String::new(),
            notice_error: false,
            client_status: String::new(),
        }
    }
}

/// 启动器初始化参数（由 `main` 从配置与数据目录准备好）。
pub struct LauncherOptions {
    pub id: String,
    pub token: String,
    pub id_server: String,
    pub audio: bool,
    pub host: HostConfig,
    pub client: ClientConfig,
}

/// 启动器主页（无参数启动）。
pub fn run_launcher(options: LauncherOptions) -> anyhow::Result<()> {
    let client = options.client.clone();
    run_app(AppSetup {
        title: format!("opendesk {} — host & connect", env!("CARGO_PKG_VERSION")),
        view: ViewState::new(Mode::Client),
        ui: Ui::new(options),
        feed: ClientFeed::idle(client),
        local: None,
    })
}

/// CLI：连接远程主机并显示画面（`opendesk connect`）。
pub fn run_client(mut config: ClientConfig) -> anyhow::Result<()> {
    let audio_enabled = Arc::new(AtomicBool::new(config.audio));
    config.audio_enabled = Some(Arc::clone(&audio_enabled));
    let (events, inputs, stop) = start_client_thread(&config);
    run_app(AppSetup {
        title: format!("opendesk {} — remote desktop", env!("CARGO_PKG_VERSION")),
        view: ViewState::new(Mode::Client),
        ui: Ui::cli(config.clone()),
        feed: ClientFeed {
            events,
            inputs,
            stop,
            audio_enabled,
            config,
            running: true,
            active: true,
        },
        local: None,
    })
}

/// CLI：本机画面回环（`opendesk local`）。
pub fn run_local(kind: SourceKind, config: PipelineConfig) -> anyhow::Result<()> {
    let pipeline = pipeline::spawn(capture::open(kind, config.max_width)?, config);
    let empty = ClientConfig {
        addr: String::new(),
        token: String::new(),
        reset_pin: false,
        audio: false,
        audio_enabled: None,
        relay: false,
        prefer_direct: true,
        direct_timeout_ms: 1500,
        relay_timeout_ms: 3000,
        id_server: String::new(),
    };
    run_app(AppSetup {
        title: "opendesk — M1 loopback".into(),
        view: ViewState::new(Mode::Local),
        ui: Ui::cli(empty.clone()),
        feed: ClientFeed::idle(empty),
        local: Some(LocalFeed {
            frames: pipeline.frames,
            stats: pipeline.stats,
        }),
    })
}

struct AppSetup {
    title: String,
    view: ViewState,
    ui: Ui,
    feed: ClientFeed,
    local: Option<LocalFeed>,
}

fn run_app(setup: AppSetup) -> anyhow::Result<()> {
    let mut app = App::new();
    app.insert_resource(ClearColor(Color::BLACK))
        .insert_resource(setup.view)
        .insert_resource(setup.ui)
        .insert_resource(setup.feed)
        .add_plugins(
            DefaultPlugins
                .set(WindowPlugin {
                    primary_window: Some(Window {
                        title: setup.title,
                        resolution: (1180, 680).into(),
                        ..default()
                    }),
                    ..default()
                })
                // 进程日志已由 crate::logging 初始化，关闭 Bevy 的 LogPlugin 避免冲突
                .disable::<bevy::log::LogPlugin>(),
        )
        // 社区文本输入实现：焦点/光标/过滤/占位符/粘贴由 bevy_text_edit 处理
        .add_plugins(TextEditPluginAnyState::any())
        .add_systems(Startup, setup_scene)
        .add_systems(
            Update,
            (
                handle_launcher_pointer,
                handle_launcher_keyboard,
                poll_host_events,
                update_launcher_ui,
                update_field_focus,
                poll_local_frames,
                poll_client_events,
                fit_video,
                handle_client_input,
                update_overlay,
                handle_common_shortcuts,
                handle_client_shortcuts,
                unfocus_fields_in_remote,
                apply_screen,
                capture_smoke_screenshot,
            )
                .chain(),
        );
    if let Some(local) = setup.local {
        app.insert_resource(local);
    }
    // 自动化冒烟测试：设置 OPENDESK_SCREENSHOT=<png 路径> 时，启动后自动截图一次
    if let Some(path) = std::env::var_os("OPENDESK_SCREENSHOT") {
        let delay_secs = std::env::var("OPENDESK_SCREENSHOT_DELAY")
            .ok()
            .and_then(|value| value.parse::<f32>().ok())
            .unwrap_or(1.5)
            .max(0.0);
        app.insert_resource(SmokeScreenshot {
            path: std::path::PathBuf::from(path),
            delay_secs,
            elapsed_secs: 0.0,
        });
    }
    app.run();
    Ok(())
}

#[derive(Resource)]
struct SmokeScreenshot {
    path: std::path::PathBuf,
    delay_secs: f32,
    elapsed_secs: f32,
}

/// 启动后等待布局稳定（默认约 1.5 s），用 Bevy 自带的截图能力保存窗口画面。
/// 可用 `OPENDESK_SCREENSHOT_DELAY=<秒>` 推迟，便于自动化测试先输入内容再截图。
fn capture_smoke_screenshot(
    time: Res<Time>,
    mut commands: Commands,
    mut request: Option<ResMut<SmokeScreenshot>>,
) {
    let Some(request) = request.as_mut() else {
        return;
    };
    request.elapsed_secs += time.delta_secs();
    if request.elapsed_secs < request.delay_secs {
        return;
    }
    use bevy::render::view::screenshot::{Screenshot, save_to_disk};
    let path = request.path.clone();
    commands
        .spawn(Screenshot::primary_window())
        .observe(save_to_disk(path));
    tracing::info!("已请求窗口截图");
    commands.remove_resource::<SmokeScreenshot>();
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

fn setup_scene(mut commands: Commands, mut images: ResMut<Assets<Image>>, ui: Res<Ui>) {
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

    spawn_overlay(&mut commands);
    if ui.launcher {
        spawn_launcher(&mut commands, &ui);
    }
}

fn spawn_overlay(commands: &mut Commands) {
    commands.spawn((
        OverlayText,
        Text::new("waiting for frames..."),
        ui_font(16.0),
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

/// 系统字体优先（中文可读）；找不到时回退到 Bevy 内嵌字体。
fn ui_font(size: f32) -> TextFont {
    let mut font = TextFont::from_font_size(FontSize::Px(size));
    font.font = FontSource::list([
        FontSource::family("Microsoft YaHei"),
        FontSource::family("Segoe UI"),
        FontSource::family("Consolas"),
        TextFont::default().font.clone(),
    ]);
    font
}

const ROOT_BG: Color = Color::srgb(0.043, 0.043, 0.063);
const PANEL_BG: Color = Color::srgb(0.086, 0.086, 0.12);
const FIELD_BG: Color = Color::srgb(0.063, 0.063, 0.094);
const FIELD_FOCUS_BG: Color = Color::srgb(0.10, 0.16, 0.28);
const BUTTON_BG: Color = Color::srgb(0.13, 0.35, 0.78);
const BUTTON_HOVER: Color = Color::srgb(0.20, 0.45, 0.92);
const BUTTON_IDLE: Color = Color::srgb(0.18, 0.18, 0.24);
const TEXT_MAIN: Color = Color::srgb(0.91, 0.91, 0.94);
const TEXT_MUTED: Color = Color::srgb(0.60, 0.60, 0.68);
const TEXT_OK: Color = Color::srgb(0.42, 0.84, 0.58);
const TEXT_ERROR: Color = Color::srgb(1.0, 0.45, 0.45);
const TEXT_ACCENT: Color = Color::srgb(0.45, 0.68, 1.0);

// 启动器布局：所有位置以窗口宽/高的比例表示，UI 与命中测试共用同一组常量。
const R_LEFTPANEL: [f32; 4] = [0.045, 0.145, 0.43, 0.80];
const R_RIGHTPANEL: [f32; 4] = [0.525, 0.145, 0.43, 0.80];
const R_TITLE: [f32; 4] = [0.045, 0.030, 0.55, 0.06];
const R_LEFTHEADER: [f32; 4] = [0.065, 0.165, 0.35, 0.05];
const R_RIGHTHEADER: [f32; 4] = [0.545, 0.165, 0.35, 0.05];
const R_HOSTID: [f32; 4] = [0.065, 0.225, 0.39, 0.06];
const R_HOSTTOKEN: [f32; 4] = [0.065, 0.315, 0.39, 0.115];
const R_HOSTSTATUS: [f32; 4] = [0.065, 0.465, 0.39, 0.19];
const R_HOSTBUTTON: [f32; 4] = [0.065, 0.835, 0.20, 0.065];
const R_HOSTAUDIO: [f32; 4] = [0.29, 0.835, 0.17, 0.065];
const R_COPYID: [f32; 4] = [0.345, 0.225, 0.09, 0.05];
const R_COPYTOKEN: [f32; 4] = [0.065, 0.665, 0.13, 0.05];
const R_ADDRESS: [f32; 4] = [0.545, 0.245, 0.39, 0.065];
const R_TOKEN: [f32; 4] = [0.545, 0.345, 0.39, 0.065];
const R_CONNECTBUTTON: [f32; 4] = [0.545, 0.465, 0.20, 0.065];
const R_CLIENTAUDIO: [f32; 4] = [0.765, 0.465, 0.17, 0.065];
const R_CLIENTSTATUS: [f32; 4] = [0.545, 0.565, 0.39, 0.28];
const R_NOTICE: [f32; 4] = [0.045, 0.960, 0.91, 0.03];
const R_HELP: [f32; 4] = [0.045, 0.915, 0.91, 0.035];

fn spawn_launcher(commands: &mut Commands, ui: &Ui) {
    let root = commands
        .spawn((
            LauncherRoot,
            Node {
                position_type: PositionType::Absolute,
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                ..default()
            },
            BackgroundColor(ROOT_BG),
            // bevy_text_edit 的 TextEditable 要求 GlobalTransform；UI 根节点补上，
            // 避免子实体出现「父节点缺少 GlobalTransform」的层级告警（B0004）。
            Transform::default(),
            GlobalTransform::default(),
        ))
        .id();

    for (part, rect) in [
        (UiPart::LeftPanel, R_LEFTPANEL),
        (UiPart::RightPanel, R_RIGHTPANEL),
    ] {
        commands.spawn((
            ChildOf(root),
            part,
            Node {
                position_type: PositionType::Absolute,
                left: Val::Percent(rect[0] * 100.0),
                top: Val::Percent(rect[1] * 100.0),
                width: Val::Percent(rect[2] * 100.0),
                height: Val::Percent(rect[3] * 100.0),
                ..default()
            },
            BackgroundColor(PANEL_BG),
        ));
    }

    for (part, rect, size) in [
        (UiPart::Title, R_TITLE, 22.0),
        (UiPart::LeftHeader, R_LEFTHEADER, 15.0),
        (UiPart::RightHeader, R_RIGHTHEADER, 15.0),
        (UiPart::HostId, R_HOSTID, 28.0),
        (UiPart::HostToken, R_HOSTTOKEN, 14.0),
        (UiPart::HostStatus, R_HOSTSTATUS, 14.0),
        (UiPart::ClientStatus, R_CLIENTSTATUS, 14.0),
        (UiPart::Notice, R_NOTICE, 14.0),
        (UiPart::Help, R_HELP, 13.0),
    ] {
        spawn_ui_text(commands, root, part, rect, size, TEXT_MUTED, Color::NONE);
    }

    for (part, rect) in [
        (UiPart::HostButton, R_HOSTBUTTON),
        (UiPart::HostAudioButton, R_HOSTAUDIO),
        (UiPart::CopyId, R_COPYID),
        (UiPart::CopyToken, R_COPYTOKEN),
        (UiPart::ConnectButton, R_CONNECTBUTTON),
        (UiPart::ClientAudioButton, R_CLIENTAUDIO),
    ] {
        spawn_ui_text(commands, root, part, rect, 15.0, TEXT_MAIN, BUTTON_BG);
    }

    spawn_text_field(
        commands,
        root,
        UiPart::Address,
        R_ADDRESS,
        &ui.prefill_addr,
        r"[0-9A-Za-z.:\[\]_-]",
        "输入 ID 或 ip:port...",
        64,
        ui.prefill_addr.is_empty(),
    );
    spawn_text_field(
        commands,
        root,
        UiPart::Token,
        R_TOKEN,
        &ui.prefill_token,
        "[0-9a-fA-F]",
        "配对令牌（十六进制，可留空用配置）...",
        128,
        !ui.prefill_addr.is_empty(),
    );
}

/// 用社区实现 `bevy_text_edit` 的 `TextEditable` 创建可编辑输入框：
/// 焦点、光标、过滤、长度限制、占位符与 Ctrl+V 粘贴都由该 crate 处理。
#[allow(clippy::too_many_arguments)]
fn spawn_text_field(
    commands: &mut Commands,
    parent: Entity,
    part: UiPart,
    rect: [f32; 4],
    initial: &str,
    filter: &str,
    placeholder: &str,
    max_length: usize,
    focused: bool,
) {
    let mut field = commands.spawn((
        ChildOf(parent),
        part,
        Text::new(initial),
        ui_font(15.0),
        TextColor(TEXT_MAIN),
        TextLayout {
            linebreak: LineBreak::NoWrap,
            ..default()
        },
        TextEditable {
            filter_in: vec![filter.to_string()],
            filter_out: Vec::new(),
            max_length,
            placeholder: placeholder.to_string(),
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(rect[0] * 100.0),
            top: Val::Percent(rect[1] * 100.0),
            width: Val::Percent(rect[2] * 100.0),
            height: Val::Percent(rect[3] * 100.0),
            padding: UiRect::all(Val::Px(8.0)),
            ..default()
        },
        BackgroundColor(FIELD_BG),
    ));
    if focused {
        field.insert(TextEditFocus);
    }
}

fn spawn_ui_text(
    commands: &mut Commands,
    parent: Entity,
    part: UiPart,
    rect: [f32; 4],
    size: f32,
    color: Color,
    background: Color,
) {
    commands.spawn((
        ChildOf(parent),
        part,
        Text::new(""),
        ui_font(size),
        TextColor(color),
        TextLayout {
            // 文本都已手工换行（令牌每 32 字符、状态用 \n），关闭自动换行，
            // 避免中文分词器缺失时的反复告警与逐帧重排版。
            linebreak: LineBreak::NoWrap,
            ..default()
        },
        Node {
            position_type: PositionType::Absolute,
            left: Val::Percent(rect[0] * 100.0),
            top: Val::Percent(rect[1] * 100.0),
            width: Val::Percent(rect[2] * 100.0),
            height: Val::Percent(rect[3] * 100.0),
            padding: UiRect::all(Val::Px(8.0)),
            ..default()
        },
        BackgroundColor(background),
    ));
}

fn rect_of(window: &Window, spec: [f32; 4]) -> Rect {
    let (width, height) = (window.width(), window.height());
    Rect::new(
        spec[0] * width,
        spec[1] * height,
        (spec[0] + spec[2]) * width,
        (spec[1] + spec[3]) * height,
    )
}

fn button_specs() -> [(UiPart, [f32; 4]); 6] {
    [
        (UiPart::HostButton, R_HOSTBUTTON),
        (UiPart::HostAudioButton, R_HOSTAUDIO),
        (UiPart::CopyId, R_COPYID),
        (UiPart::CopyToken, R_COPYTOKEN),
        (UiPart::ConnectButton, R_CONNECTBUTTON),
        (UiPart::ClientAudioButton, R_CLIENTAUDIO),
    ]
}

/// 从两个可编辑输入框读取当前文本（去掉 `bevy_text_edit` 显示的 `|` 光标字符）。
fn read_fields(fields: &Query<(&UiPart, &Text, &TextEditable)>) -> (String, String) {
    let mut addr = String::new();
    let mut token = String::new();
    for (part, text, editable) in fields {
        if editable.is_placeholder_shown {
            continue;
        }
        let value = text.0.replace('|', "");
        match part {
            UiPart::Address => addr = value.trim().to_string(),
            UiPart::Token => token = value.trim().to_string(),
            _ => {}
        }
    }
    (addr, token)
}

fn handle_launcher_pointer(
    mut ui: ResMut<Ui>,
    mut feed: ResMut<ClientFeed>,
    buttons: Res<ButtonInput<MouseButton>>,
    windows: Query<&Window, With<PrimaryWindow>>,
    fields: Query<(&UiPart, &Text, &TextEditable)>,
) {
    if ui.screen != Screen::Launcher || !buttons.just_pressed(MouseButton::Left) {
        return;
    }
    let Ok(window) = windows.single() else {
        return;
    };
    let Some(cursor) = window.cursor_position() else {
        return;
    };

    for (part, spec) in button_specs() {
        if !rect_of(window, spec).contains(cursor) {
            continue;
        }
        match part {
            UiPart::HostButton => toggle_host(&mut ui),
            UiPart::HostAudioButton => toggle_host_audio(&mut ui),
            UiPart::ClientAudioButton => toggle_client_audio(&mut ui, &mut feed),
            UiPart::CopyId => {
                let value = ui.id.clone();
                copy_to_clipboard(&mut ui, value, "ID");
            }
            UiPart::CopyToken => {
                let value = ui.token.clone();
                copy_to_clipboard(&mut ui, value, "令牌");
            }
            UiPart::ConnectButton => {
                let (addr, token) = read_fields(&fields);
                connect_client(&mut ui, &mut feed, addr, token);
            }
            _ => {}
        }
        return;
    }
}

fn copy_to_clipboard(ui: &mut Ui, text: String, what: &str) {
    if text.is_empty() {
        ui.notice = format!("没有可复制的{what}");
        ui.notice_error = true;
        return;
    }
    match clipboard::set_text(&text) {
        Ok(()) => {
            ui.notice = format!("{what}已复制到剪贴板");
            ui.notice_error = false;
        }
        Err(err) => {
            ui.notice = format!("复制{what}失败：{err:#}");
            ui.notice_error = true;
        }
    }
}

fn toggle_host(ui: &mut Ui) {
    if let Some(running) = ui.host.take() {
        // 保留运行时的音频开关状态，下次开始共享沿用
        ui.audio_capture = running.handle.audio_enabled();
        running.handle.stop();
        // 主机线程在 endpoint.close 后很快退出；这里等它结束，避免立即重启时端口仍被占用
        match running.handle.join() {
            Ok(()) => {
                ui.notice = "已停止共享".into();
                ui.notice_error = false;
            }
            Err(err) => {
                ui.notice = format!("停止共享时出错：{err:#}");
                ui.notice_error = true;
            }
        }
        return;
    }

    let (event_tx, event_rx) = bounded(128);
    let mut config = ui.host_template.clone();
    config.id = Some(ui.id.clone());
    config.audio = ui.audio_capture;
    config.audio_enabled = None;
    config.id_server = if ui.id_server.is_empty() {
        None
    } else {
        Some(ui.id_server.clone())
    };
    config.events = Some(event_tx);
    config.stop = Some(Arc::new(AtomicBool::new(false)));
    match host::start(config) {
        Ok(handle) => {
            ui.notice = format!(
                "已在端口 {} 开始共享{}",
                handle.info.port,
                if handle.audio_enabled() {
                    "（音频开）"
                } else {
                    "（音频关）"
                }
            );
            ui.notice_error = false;
            ui.host = Some(RunningHost {
                handle,
                events: event_rx,
                peer: None,
                id_registered: false,
                audio_error: None,
            });
        }
        Err(err) => {
            ui.notice = format!("开始共享失败：{err:#}");
            ui.notice_error = true;
        }
    }
}

/// 运行时切换主机系统声音采集；未共享时切换下次开始共享的默认值。
fn toggle_host_audio(ui: &mut Ui) {
    if let Some(running) = &ui.host {
        if !running.handle.audio_available() {
            ui.notice =
                "主机启动时已禁用音频（[audio] enabled=false），请修改配置并重启共享".into();
            ui.notice_error = true;
            return;
        }
        let next = !running.handle.audio_enabled();
        running.handle.set_audio_enabled(next);
        ui.notice = if next {
            "已开启主机音频".into()
        } else {
            "已关闭主机音频".into()
        };
        ui.notice_error = false;
        return;
    }
    ui.audio_capture = !ui.audio_capture;
    ui.notice = format!("下次开始共享时主机音频：{}", on_off(ui.audio_capture));
    ui.notice_error = false;
}

/// 运行时切换客户端远程音频播放；未连接时切换下次连接的默认值。
fn toggle_client_audio(ui: &mut Ui, feed: &mut ClientFeed) {
    if feed.active {
        let next = !feed.audio_enabled.load(Ordering::Relaxed);
        feed.audio_enabled.store(next, Ordering::Relaxed);
        ui.client_status = format!("远程音频：{}（F4 切换）", on_off(next));
        ui.notice = ui.client_status.clone();
        ui.notice_error = false;
        return;
    }
    ui.audio_playback = !ui.audio_playback;
    ui.notice = format!("下次连接时远程音频：{}", on_off(ui.audio_playback));
    ui.notice_error = false;
}

fn connect_client(ui: &mut Ui, feed: &mut ClientFeed, addr: String, token: String) {
    if feed.active {
        return;
    }
    let addr = addr.trim().to_string();
    if addr.is_empty() {
        ui.notice = "请先输入远程 ID 或 ip:port".into();
        ui.notice_error = true;
        return;
    }
    if crate::config::valid_instance_id(&addr) && ui.id_server.is_empty() {
        ui.notice = "按 ID 连接需要 ID 服务地址（config.toml 的 [id].server）".into();
        ui.notice_error = true;
        return;
    }
    let mut token = token.trim().to_string();
    if token.is_empty() {
        token = ui.token.clone();
    }
    let audio_enabled = Arc::new(AtomicBool::new(ui.audio_playback));
    let config = ClientConfig {
        addr,
        token,
        reset_pin: false,
        audio: ui.audio_playback,
        audio_enabled: Some(Arc::clone(&audio_enabled)),
        relay: false,
        prefer_direct: true,
        direct_timeout_ms: 1500,
        relay_timeout_ms: 3000,
        id_server: ui.id_server.clone(),
    };
    let (events, inputs, stop) = start_client_thread(&config);
    feed.events = events;
    feed.inputs = inputs;
    feed.stop = stop;
    feed.audio_enabled = audio_enabled;
    feed.config = config;
    feed.running = true;
    feed.active = true;
    ui.client_status = "正在连接…".into();
    ui.notice.clear();
    ui.screen = Screen::Remote;
}

fn handle_launcher_keyboard(
    mut ui: ResMut<Ui>,
    mut feed: ResMut<ClientFeed>,
    keys: Res<ButtonInput<KeyCode>>,
    mut exit: MessageWriter<AppExit>,
    fields: Query<(&UiPart, &Text, &TextEditable)>,
) {
    if ui.screen != Screen::Launcher {
        return;
    }
    if keys.just_pressed(KeyCode::Escape) {
        exit.write(AppExit::Success);
        return;
    }
    if keys.just_pressed(KeyCode::Enter) {
        let (addr, token) = read_fields(&fields);
        connect_client(&mut ui, &mut feed, addr, token);
    }
}

fn poll_host_events(mut ui: ResMut<Ui>) {
    let ui = &mut *ui;
    let Ui {
        host,
        notice,
        notice_error,
        ..
    } = ui;
    let Some(running) = host.as_mut() else {
        return;
    };
    while let Ok(event) = running.events.try_recv() {
        match event {
            HostEvent::ClientConnected { peer } => {
                running.peer = Some(peer);
            }
            HostEvent::ClientDisconnected { .. } => {
                running.peer = None;
            }
            HostEvent::IdRegistered { .. } => {
                running.id_registered = true;
            }
            HostEvent::IdFailed { message } => {
                running.id_registered = false;
                *notice = format!("ID 注册失败：{message}");
                *notice_error = true;
            }
            HostEvent::AudioError { message } => {
                running.audio_error = Some(message);
            }
        }
    }
}

fn wrap_hex(text: &str, width: usize) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / width + 1);
    for (index, chunk) in text.as_bytes().chunks(width).enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&String::from_utf8_lossy(chunk));
    }
    out
}

fn update_launcher_ui(
    ui: Res<Ui>,
    feed: Res<ClientFeed>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut texts: Query<(&UiPart, &mut Text, &mut TextColor, &mut BackgroundColor)>,
) {
    let cursor = windows
        .single()
        .ok()
        .and_then(|window| window.cursor_position());
    let hovering = |spec: [f32; 4]| {
        cursor
            .zip(windows.single().ok())
            .is_some_and(|(pos, window)| rect_of(window, spec).contains(pos))
    };

    let host_audio = match &ui.host {
        Some(running) => on_off(running.handle.audio_enabled()),
        None => on_off(ui.audio_capture),
    };
    let host_status = match &ui.host {
        None => format!(
            "状态：未共享\n音频：{}\nID 服务：{}",
            host_audio,
            if ui.id_server.is_empty() {
                "未启用"
            } else {
                &ui.id_server
            }
        ),
        Some(running) => {
            let mut status = format!(
                "状态：共享中（端口 {}）\n客户端：{}\n音频：{}",
                running.handle.info.port,
                running.peer.as_deref().unwrap_or("无"),
                host_audio
            );
            if !running.handle.audio_available() {
                status.push_str("（启动配置禁用）");
            }
            if !ui.id_server.is_empty() {
                status.push_str(&format!(
                    "\nID 服务：{}（{}）",
                    ui.id_server,
                    if running.id_registered {
                        "已注册"
                    } else {
                        "未注册"
                    }
                ));
            }
            if let Some(err) = &running.audio_error {
                status.push_str(&format!("\n音频错误：{err}"));
            }
            status
        }
    };
    let playback_on = if feed.active {
        feed.audio_enabled.load(Ordering::Relaxed)
    } else {
        ui.audio_playback
    };

    for (part, mut text, mut color, mut background) in &mut texts {
        // 输入框的文本、光标、占位符与颜色由 bevy_text_edit 管理，这里不再覆盖
        if matches!(part, UiPart::Address | UiPart::Token) {
            continue;
        }
        let (content, fg, bg) = match *part {
            UiPart::Title => (
                format!("opendesk {}  图形启动器", env!("CARGO_PKG_VERSION")),
                TEXT_MAIN,
                Color::NONE,
            ),
            UiPart::LeftHeader => ("本机（主机）".to_string(), TEXT_ACCENT, Color::NONE),
            UiPart::RightHeader => ("连接远程桌面".to_string(), TEXT_ACCENT, Color::NONE),
            UiPart::HostId => (
                format!(
                    "ID  {}{}",
                    ui.id,
                    if ui.host.is_some() {
                        "   （共享中）"
                    } else {
                        ""
                    }
                ),
                TEXT_MAIN,
                Color::NONE,
            ),
            UiPart::HostToken => (
                format!("配对令牌\n{}", wrap_hex(&ui.token, 32)),
                TEXT_MUTED,
                Color::NONE,
            ),
            UiPart::HostStatus => (host_status.clone(), TEXT_MUTED, Color::NONE),
            UiPart::HostButton => {
                let (label, base) = if ui.host.is_some() {
                    ("停止共享", Color::srgb(0.55, 0.20, 0.20))
                } else {
                    ("开始共享", BUTTON_BG)
                };
                let bg = if hovering(R_HOSTBUTTON) {
                    BUTTON_HOVER
                } else {
                    base
                };
                (label.to_string(), TEXT_MAIN, bg)
            }
            UiPart::HostAudioButton => {
                let enabled = match &ui.host {
                    Some(running) => running.handle.audio_enabled(),
                    None => ui.audio_capture,
                };
                let label = if enabled {
                    "关闭主机音频"
                } else {
                    "开启主机音频"
                };
                (
                    label.to_string(),
                    TEXT_MAIN,
                    if hovering(R_HOSTAUDIO) {
                        BUTTON_HOVER
                    } else {
                        BUTTON_IDLE
                    },
                )
            }
            UiPart::CopyId => (
                "复制 ID".to_string(),
                TEXT_MAIN,
                if hovering(R_COPYID) {
                    BUTTON_HOVER
                } else {
                    BUTTON_IDLE
                },
            ),
            UiPart::CopyToken => (
                "复制令牌".to_string(),
                TEXT_MAIN,
                if hovering(R_COPYTOKEN) {
                    BUTTON_HOVER
                } else {
                    BUTTON_IDLE
                },
            ),
            UiPart::Address | UiPart::Token => continue,
            UiPart::ConnectButton => {
                let (label, base) = if feed.active {
                    ("连接中...", BUTTON_IDLE)
                } else {
                    ("连接", BUTTON_BG)
                };
                (
                    label.to_string(),
                    TEXT_MAIN,
                    if hovering(R_CONNECTBUTTON) {
                        BUTTON_HOVER
                    } else {
                        base
                    },
                )
            }
            UiPart::ClientAudioButton => {
                let label = if playback_on {
                    "关闭远程音频"
                } else {
                    "开启远程音频"
                };
                (
                    label.to_string(),
                    TEXT_MAIN,
                    if hovering(R_CLIENTAUDIO) {
                        BUTTON_HOVER
                    } else {
                        BUTTON_IDLE
                    },
                )
            }
            UiPart::ClientStatus => (
                format!(
                    "{}\n远程音频：{}（F4 切换）",
                    ui.client_status,
                    on_off(playback_on)
                ),
                TEXT_MUTED,
                Color::NONE,
            ),
            UiPart::Notice => (
                ui.notice.clone(),
                if ui.notice_error { TEXT_ERROR } else { TEXT_OK },
                Color::NONE,
            ),
            UiPart::Help => (
                "Enter 连接   点击输入框输入   Ctrl+V 粘贴   F4 远程音频   F12 返回启动器   \
                 F3 统计   F11 全屏   Esc 退出"
                    .to_string(),
                TEXT_MUTED,
                Color::NONE,
            ),
            UiPart::LeftPanel | UiPart::RightPanel => (String::new(), TEXT_MUTED, PANEL_BG),
        };
        if text.0 != content {
            text.0 = content;
        }
        if color.0 != fg {
            color.0 = fg;
        }
        if background.0 != bg {
            background.0 = bg;
        }
    }
}

fn on_off(value: bool) -> &'static str {
    if value { "开" } else { "关" }
}

/// 焦点高亮：输入框的焦点状态由 `bevy_text_edit` 的 `TextEditFocus` 维护。
fn update_field_focus(mut fields: Query<(&UiPart, &mut BackgroundColor, Has<TextEditFocus>)>) {
    for (part, mut background, focused) in &mut fields {
        if !matches!(part, UiPart::Address | UiPart::Token) {
            continue;
        }
        let bg = if focused { FIELD_FOCUS_BG } else { FIELD_BG };
        if background.0 != bg {
            background.0 = bg;
        }
    }
}

/// 进入远程画面后取消输入框焦点：启动器被隐藏时仍保持焦点会让键盘输入继续写进隐藏文本框。
fn unfocus_fields_in_remote(
    mut commands: Commands,
    ui: Res<Ui>,
    mut fields: Query<(Entity, &mut Text, Option<&CursorPosition>), With<TextEditFocus>>,
) {
    if ui.screen != Screen::Remote {
        return;
    }
    for (entity, mut text, cursor) in &mut fields {
        if let Some(cursor) = cursor
            && cursor.pos < text.len()
        {
            // 去掉 bevy_text_edit 显示的 | 光标字符
            text.remove(cursor.pos);
        }
        commands
            .entity(entity)
            .remove::<TextEditFocus>()
            .remove::<CursorPosition>();
    }
}

fn apply_screen(
    ui: Res<Ui>,
    mut roots: Query<&mut Node, (With<LauncherRoot>, Without<OverlayText>)>,
    mut sprites: Query<&mut Visibility, With<VideoSprite>>,
    mut overlays: Query<&mut Node, (With<OverlayText>, Without<LauncherRoot>)>,
) {
    let launcher = ui.screen == Screen::Launcher;
    for mut node in &mut roots {
        node.display = if launcher {
            Display::Flex
        } else {
            Display::None
        };
    }
    for mut visibility in &mut sprites {
        *visibility = if launcher {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        };
    }
    if launcher {
        for mut node in &mut overlays {
            node.display = Display::None;
        }
    }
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
    local: Option<Res<LocalFeed>>,
    mut view: ResMut<ViewState>,
    mut images: ResMut<Assets<Image>>,
    mut sprites: Query<&mut Sprite, With<VideoSprite>>,
) {
    let Some(local) = local else {
        return;
    };
    let mut latest: Option<DecodedFrame> = None;
    while let Ok(frame) = local.frames.try_recv() {
        latest = Some(frame);
    }
    if let Some(frame) = latest {
        apply_frame(&mut view, frame, &mut images, &mut sprites);
        view.snapshot.dropped = local.stats.dropped();
    }
}

fn poll_client_events(
    mut ui: ResMut<Ui>,
    mut view: ResMut<ViewState>,
    mut feed: ResMut<ClientFeed>,
    mut images: ResMut<Assets<Image>>,
    mut sprites: Query<&mut Sprite, With<VideoSprite>>,
) {
    while let Ok(event) = feed.events.try_recv() {
        match event {
            ClientEvent::Connecting { attempt } => {
                feed.running = true;
                view.status = format!("正在连接…（第 {} 次）", attempt + 1);
                ui.client_status = "正在连接…".into();
            }
            ClientEvent::Connected { path, .. } => {
                view.path = path.to_string();
                feed.running = true;
                view.status = "已连接".into();
                ui.client_status = format!("已连接（{}）", path);
                ui.notice.clear();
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
                audio_fps,
            } => {
                view.fps.set(fps);
                view.snapshot.mbps = mbps;
                view.snapshot.rtt_ms = rtt_ms;
                view.snapshot.input_p50_ms = input_p50_ms;
                view.snapshot.input_p95_ms = input_p95_ms;
                view.snapshot.input_samples = input_samples;
                view.snapshot.audio_fps = audio_fps;
                if decode_ms > 0.0 {
                    view.snapshot.decode_ms = decode_ms;
                }
            }
            ClientEvent::Disconnected { reason, will_retry } => {
                feed.running = will_retry;
                if !will_retry {
                    feed.active = false;
                }
                view.status = if will_retry {
                    format!("重连中：{reason}")
                } else {
                    format!("已断开：{reason}（R 重连，F12 返回启动器）")
                };
                ui.client_status = view.status.clone();
            }
        }
    }
}

/// 把本地键鼠事件转成协议输入事件并上行（M3）。
fn handle_client_input(
    ui: Res<Ui>,
    feed: Res<ClientFeed>,
    view: Res<ViewState>,
    keys: Res<ButtonInput<KeyCode>>,
    buttons: Res<ButtonInput<MouseButton>>,
    scroll: Res<AccumulatedMouseScroll>,
    windows: Query<&Window, With<PrimaryWindow>>,
) {
    if ui.screen != Screen::Remote || view.mode != Mode::Client || !feed.active {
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
        // F4 是本地远程音频开关，不转发给主机
        if *code == KeyCode::F4 {
            continue;
        }
        if let Some(key) = map_key(*code) {
            let _ = feed.inputs.try_send(InputEvent::Key { key, pressed: true });
        }
    }
    for code in keys.get_just_released() {
        if *code == KeyCode::F4 {
            continue;
        }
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
    ui: Res<Ui>,
    view: Res<ViewState>,
    feed: Res<ClientFeed>,
    mut query: Query<(&mut Text, &mut Node), With<OverlayText>>,
) {
    let Ok((mut text, mut node)) = query.single_mut() else {
        return;
    };
    if ui.screen == Screen::Launcher {
        node.display = Display::None;
        return;
    }
    node.display = if view.overlay {
        Display::Flex
    } else {
        Display::None
    };
    if !view.overlay {
        return;
    }
    let s = view.snapshot;
    let audio_state = if view.mode == Mode::Client && !feed.audio_enabled.load(Ordering::Relaxed) {
        " (muted)"
    } else {
        ""
    };
    let content = match view.mode {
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
            "opendesk 0.0.1 remote  |  {:.1} fps  |  {}x{}  |  {:.1} Mbps  |  rtt {:.1} ms  |  decode {:.1} ms  |  path {}  |  audio {:.0}/s{}\ninput p50 {:.1} ms   p95 {:.1} ms   ({} samples)   {}",
            view.fps.fps,
            s.width,
            s.height,
            s.mbps,
            s.rtt_ms,
            s.decode_ms,
            view.path,
            s.audio_fps,
            audio_state,
            s.input_p50_ms,
            s.input_p95_ms,
            s.input_samples,
            view.status
        ),
    };
    if text.0 != content {
        text.0 = content;
    }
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
    mut ui: ResMut<Ui>,
    mut feed: ResMut<ClientFeed>,
    mut view: ResMut<ViewState>,
) {
    if ui.screen != Screen::Remote {
        return;
    }
    if keys.just_pressed(KeyCode::F4) {
        let next = !feed.audio_enabled.load(Ordering::Relaxed);
        feed.audio_enabled.store(next, Ordering::Relaxed);
        ui.client_status = format!("远程音频：{}（F4 切换）", on_off(next));
        ui.notice = ui.client_status.clone();
        ui.notice_error = false;
    }
    if keys.just_pressed(KeyCode::F12) && (feed.active || ui.launcher) {
        // 先释放主机端按键，再通知会话线程停止
        let _ = feed.inputs.try_send(InputEvent::ReleaseAll);
        feed.stop.store(true, Ordering::Relaxed);
        feed.active = false;
        feed.running = false;
        ui.audio_playback = feed.audio_enabled.load(Ordering::Relaxed);
        view.status = "已断开".into();
        ui.client_status = "已断开（F12）".into();
        if ui.launcher {
            ui.screen = Screen::Launcher;
        }
        return;
    }
    if keys.just_pressed(KeyCode::KeyR) && !feed.running {
        let (events, inputs, stop) = start_client_thread(&feed.config);
        feed.events = events;
        feed.inputs = inputs;
        feed.stop = stop;
        feed.running = true;
        feed.active = true;
        view.status = "正在重连…".into();
        ui.client_status = "正在重连…".into();
    }
}
