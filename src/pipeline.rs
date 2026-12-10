//! M1 本机画面管线：采集 → 编码 → 解码，跨线程通过有界通道连接。
//!
//! 通道容量小而固定，满时丢弃旧帧，保证延迟不会累积——
//! 这是 `docs/architecture.md` 第 5.3 节约定的简化版（M1 无网络发送环节）。

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};

use crate::capture::FrameSource;
use crate::decode::{self, DecodedFrame};
use crate::encode;

/// 管线参数，默认值与 `docs/architecture.md` 第 8 节一致。
#[derive(Debug, Clone, Copy)]
pub struct PipelineConfig {
    pub fps: f32,
    pub max_width: u32,
    pub jpeg_quality: u8,
    /// 横向条纹数：越多并行编码越快，但单帧由多段 JPEG 组成
    pub strips: usize,
}

impl Default for PipelineConfig {
    fn default() -> Self {
        Self {
            fps: 20.0,
            max_width: 1920,
            jpeg_quality: 70,
            strips: 4,
        }
    }
}

/// 管线运行统计，供 F3 叠加层与无头验证读取。
#[derive(Debug, Default)]
pub struct PipelineStats {
    captured: AtomicU64,
    encoded: AtomicU64,
    decoded: AtomicU64,
    dropped: AtomicU64,
    last_encode_ms: AtomicU32,
    last_decode_ms: AtomicU32,
    last_jpeg_bytes: AtomicU64,
}

impl PipelineStats {
    pub fn captured(&self) -> u64 {
        self.captured.load(Ordering::Relaxed)
    }
    pub fn encoded(&self) -> u64 {
        self.encoded.load(Ordering::Relaxed)
    }
    pub fn decoded(&self) -> u64 {
        self.decoded.load(Ordering::Relaxed)
    }
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
    pub fn last_encode_ms(&self) -> f32 {
        f32::from_bits(self.last_encode_ms.load(Ordering::Relaxed))
    }
    pub fn last_decode_ms(&self) -> f32 {
        f32::from_bits(self.last_decode_ms.load(Ordering::Relaxed))
    }
    pub fn last_jpeg_bytes(&self) -> u64 {
        self.last_jpeg_bytes.load(Ordering::Relaxed)
    }
}

/// 已启动的管线：持有解码输出端与统计。
pub struct Pipeline {
    pub frames: Receiver<DecodedFrame>,
    pub stats: Arc<PipelineStats>,
}

/// 启动采集、编码、解码三个线程，返回解码输出端。
///
/// 线程随进程退出而结束；单个帧源出错时该线程停止发送，接收端进入空转。
pub fn spawn(mut source: Box<dyn FrameSource>, config: PipelineConfig) -> Pipeline {
    let stats = Arc::new(PipelineStats::default());

    let (raw_tx, raw_rx) = bounded::<crate::capture::Frame>(1);
    let (encoded_tx, encoded_rx) = bounded(2);
    let (decoded_tx, decoded_rx) = bounded(1);

    // 采集线程：按目标帧率节奏抓帧，编码队列满时丢旧帧
    {
        let stats = Arc::clone(&stats);
        let drop_rx = raw_rx.clone();
        let interval = Duration::from_secs_f32(1.0 / config.fps.max(1.0));
        thread::Builder::new()
            .name("opendesk-capture".into())
            .spawn(move || {
                let mut deadline = Instant::now();
                loop {
                    match source.next_frame() {
                        Ok(frame) => {
                            stats.captured.fetch_add(1, Ordering::Relaxed);
                            push_latest(&raw_tx, &drop_rx, frame, &stats);
                        }
                        Err(err) => {
                            eprintln!("采集失败，线程停止: {err:#}");
                            return;
                        }
                    }
                    deadline += interval;
                    let now = Instant::now();
                    if deadline > now {
                        thread::sleep(deadline - now);
                    } else {
                        // 落后时重置节奏，避免补帧造成突发
                        deadline = now;
                    }
                }
            })
            .expect("无法创建采集线程");
    }

    // 编码线程
    let config_for_encode = config;
    {
        let stats = Arc::clone(&stats);
        let drop_rx = encoded_rx.clone();
        thread::Builder::new()
            .name("opendesk-encode".into())
            .spawn(move || {
                while let Ok(frame) = raw_rx.recv() {
                    match encode::encode(
                        frame,
                        config_for_encode.max_width,
                        config_for_encode.jpeg_quality,
                        config_for_encode.strips,
                    ) {
                        Ok(encoded) => {
                            stats.encoded.fetch_add(1, Ordering::Relaxed);
                            stats
                                .last_encode_ms
                                .store(encoded.encode_ms.to_bits(), Ordering::Relaxed);
                            stats
                                .last_jpeg_bytes
                                .store(encoded.jpeg_len() as u64, Ordering::Relaxed);
                            push_latest(&encoded_tx, &drop_rx, encoded, &stats);
                        }
                        Err(err) => eprintln!("编码失败: {err:#}"),
                    }
                }
            })
            .expect("无法创建编码线程");
    }

    // 解码线程：输出通道容量 1，满了丢弃新帧，避免与渲染端抢帧
    {
        let stats = Arc::clone(&stats);
        thread::Builder::new()
            .name("opendesk-decode".into())
            .spawn(move || {
                while let Ok(frame) = encoded_rx.recv() {
                    match decode::decode(frame) {
                        Ok(decoded) => {
                            stats.decoded.fetch_add(1, Ordering::Relaxed);
                            stats
                                .last_decode_ms
                                .store(decoded.decode_ms.to_bits(), Ordering::Relaxed);
                            match decoded_tx.try_send(decoded) {
                                Ok(()) => {}
                                Err(TrySendError::Full(_)) => {
                                    stats.dropped.fetch_add(1, Ordering::Relaxed);
                                }
                                Err(TrySendError::Disconnected(_)) => return,
                            }
                        }
                        Err(err) => eprintln!("解码失败: {err:#}"),
                    }
                }
            })
            .expect("无法创建解码线程");
    }

    Pipeline {
        frames: decoded_rx,
        stats,
    }
}

/// 向容量为 1–2 的通道投递最新值：满时先丢弃最旧的，再发送新值。
fn push_latest<T>(tx: &Sender<T>, rx: &Receiver<T>, mut value: T, stats: &PipelineStats) {
    loop {
        match tx.try_send(value) {
            Ok(()) => return,
            Err(TrySendError::Full(returned)) => {
                // 丢弃最旧的未处理帧，保持低延迟
                let _ = rx.try_recv();
                stats.dropped.fetch_add(1, Ordering::Relaxed);
                value = returned;
            }
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// 无头验证：跑指定时长，输出帧率与耗时，返回是否达到 M1 目标（平均 ≥ 18 fps）。
pub fn run_headless(
    source: Box<dyn FrameSource>,
    config: PipelineConfig,
    seconds: f32,
) -> Result<bool> {
    let pipeline = spawn(source, config);
    let started = Instant::now();
    let mut frames = 0u32;
    let mut capture_sum = 0.0f64;
    let mut encode_sum = 0.0f64;
    let mut decode_sum = 0.0f64;
    let mut latency_sum = 0.0f64;
    let mut jpeg_sum = 0u64;
    let mut last: Option<(u32, u32)> = None;

    while started.elapsed().as_secs_f32() < seconds {
        match pipeline.frames.recv_timeout(Duration::from_millis(500)) {
            Ok(frame) => {
                frames += 1;
                capture_sum += frame.capture_ms as f64;
                encode_sum += frame.encode_ms as f64;
                decode_sum += frame.decode_ms as f64;
                latency_sum += frame.latency_ms as f64;
                jpeg_sum += frame.jpeg_len as u64;
                last = Some((frame.width, frame.height));
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if frames == 0 {
                    anyhow::bail!("管线在 500 ms 内没有产出任何帧");
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }

    let elapsed = started.elapsed().as_secs_f32();
    let fps = frames as f32 / elapsed;
    if frames == 0 {
        anyhow::bail!("管线没有产出帧");
    }
    let n = frames as f64;
    println!(
        "帧数 {frames} / {:.1}s => {:.1} fps；尺寸 {:?}；平均采集 {:.1} ms、编码 {:.1} ms、解码 {:.1} ms、捕获→解码 {:.1} ms；平均 JPEG {:.0} KB；丢弃 {}",
        elapsed,
        fps,
        last,
        capture_sum / n,
        encode_sum / n,
        decode_sum / n,
        latency_sum / n,
        (jpeg_sum as f64 / n) / 1024.0,
        pipeline.stats.dropped(),
    );
    Ok(fps >= 18.0)
}
