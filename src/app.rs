//! Bevy 预览窗口：把解码后的帧写入纹理，等比缩放显示，F3 显示统计、F11 全屏。

use std::sync::Arc;
use std::time::Instant;

use bevy::asset::RenderAssetUsages;
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use bevy::text::FontSize;
use bevy::ui::Display;
use bevy::window::{MonitorSelection, PrimaryWindow, WindowMode};
use crossbeam_channel::Receiver;

use crate::capture::{self, SourceKind};
use crate::decode::DecodedFrame;
use crate::pipeline::{self, PipelineConfig, PipelineStats};

#[derive(Component)]
struct VideoSprite;

#[derive(Component)]
struct OverlayText;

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
}

#[derive(Resource)]
struct PreviewState {
    frames: Receiver<DecodedFrame>,
    stats: Arc<PipelineStats>,
    texture: Option<Handle<Image>>,
    size: (u32, u32),
    overlay: bool,
    fps: FpsCounter,
    snapshot: Snapshot,
}

impl PreviewState {
    fn new(rx: Receiver<DecodedFrame>, stats: Arc<PipelineStats>) -> Self {
        Self {
            frames: rx,
            stats,
            texture: None,
            size: (0, 0),
            overlay: true,
            fps: FpsCounter::new(),
            snapshot: Snapshot::default(),
        }
    }
}

/// 启动预览窗口。`kind` 为帧源（合成画面或屏幕）。
pub fn run(kind: SourceKind, config: PipelineConfig) -> anyhow::Result<()> {
    let pipeline = pipeline::spawn(capture::open(kind, config.max_width)?, config);

    App::new()
        .insert_resource(ClearColor(Color::BLACK))
        .insert_resource(PreviewState::new(pipeline.frames, pipeline.stats))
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
            (apply_frames, fit_video, update_overlay, handle_shortcuts),
        )
        .run();

    Ok(())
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
fn apply_frames(
    mut state: ResMut<PreviewState>,
    mut images: ResMut<Assets<Image>>,
    mut sprites: Query<&mut Sprite, With<VideoSprite>>,
) {
    let mut latest: Option<DecodedFrame> = None;
    while let Ok(frame) = state.frames.try_recv() {
        state.fps.tick();
        latest = Some(frame);
    }
    let Some(frame) = latest else {
        return;
    };

    let resized = state.texture.is_none() || state.size != (frame.width, frame.height);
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
        state.texture = Some(handle);
        state.size = (frame.width, frame.height);
    } else if let Some(handle) = state.texture.as_ref()
        && let Some(mut image) = images.get_mut(handle)
        && let Some(data) = image.data.as_mut()
    {
        data.copy_from_slice(&frame.rgba);
    }

    state.snapshot = Snapshot {
        width: frame.width,
        height: frame.height,
        jpeg_kb: frame.jpeg_len as f32 / 1024.0,
        capture_ms: frame.capture_ms,
        encode_ms: frame.encode_ms,
        decode_ms: frame.decode_ms,
        latency_ms: frame.latency_ms,
        dropped: state.stats.dropped(),
    };
}

/// 等比缩放到窗口，居中留黑边（对应 docs/mvp.md AC-3）。
fn fit_video(
    state: Res<PreviewState>,
    windows: Query<&Window, With<PrimaryWindow>>,
    mut sprites: Query<&mut Transform, With<VideoSprite>>,
) {
    let Ok(window) = windows.single() else {
        return;
    };
    let (width, height) = state.size;
    if width == 0 || height == 0 {
        return;
    }
    let scale = (window.width() / width as f32).min(window.height() / height as f32);
    if let Ok(mut transform) = sprites.single_mut() {
        transform.scale = Vec3::splat(scale);
        transform.translation = Vec3::ZERO;
    }
}

fn update_overlay(
    state: Res<PreviewState>,
    mut query: Query<(&mut Text, &mut Node), With<OverlayText>>,
) {
    let Ok((mut text, mut node)) = query.single_mut() else {
        return;
    };
    node.display = if state.overlay {
        Display::Flex
    } else {
        Display::None
    };
    if state.overlay {
        let s = state.snapshot;
        text.0 = format!(
            "opendesk M1 loopback  |  {:.1} fps  |  {}x{}  |  JPEG {:.0} KB\ncapture {:.1} ms   encode {:.1} ms   decode {:.1} ms   glass {:.1} ms   dropped {}",
            state.fps.fps,
            s.width,
            s.height,
            s.jpeg_kb,
            s.capture_ms,
            s.encode_ms,
            s.decode_ms,
            s.latency_ms,
            s.dropped
        );
    }
}

fn handle_shortcuts(
    keys: Res<ButtonInput<KeyCode>>,
    mut state: ResMut<PreviewState>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
) {
    if keys.just_pressed(KeyCode::F3) {
        state.overlay = !state.overlay;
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
