//! 音频：主机采集系统声音并用 Opus 编码，客户端解码后用 cpal 播放。
//!
//! 链路参数固定为 **48 kHz / 立体声 / 20 ms 一帧（960 采样/声道）**：
//! - 主机（Windows）：WASAPI 回环采集默认渲染设备，共享模式下由音频引擎把
//!   混合格式重采样为 48 kHz / 16 bit / 立体声，Opus 编码后经协议 `Audio` 消息下发；
//! - 客户端：Opus 解码为 f32，按输出设备采样率线性重采样、按声道数映射后写入
//!   有界环形缓冲，由 cpal 回调消费。缓冲只保留约 1 秒，溢出丢最旧数据以控制延迟。
//!
//! 任何一侧没有音频设备时只打印警告，音视频/输入功能继续工作。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// Opus 采样率。
pub const SAMPLE_RATE: u32 = 48_000;
/// 声道数（固定立体声）。
pub const CHANNELS: usize = 2;
/// 每个 Opus 帧的采样数（20 ms）。
pub const FRAME_SAMPLES: usize = 960;
/// 每个 Opus 帧的 i16 采样数（含声道）。
pub const FRAME_INTERLEAVED: usize = FRAME_SAMPLES * CHANNELS;

/// 主机侧 Opus 编码器：把定长 i16 PCM 帧编码成 Opus 包。
pub struct AudioEncoder {
    encoder: audiopus::coder::Encoder,
    seq: u32,
    packet: Vec<u8>,
}

impl AudioEncoder {
    pub fn new(bitrate_kbps: u32) -> Result<Self> {
        let mut encoder = audiopus::coder::Encoder::new(
            audiopus::SampleRate::Hz48000,
            audiopus::Channels::Stereo,
            audiopus::Application::Audio,
        )
        .context("创建 Opus 编码器失败")?;
        let bitrate = bitrate_kbps.clamp(16, 256) as i32 * 1000;
        encoder
            .set_bitrate(audiopus::Bitrate::BitsPerSecond(bitrate))
            .context("设置 Opus 码率失败")?;
        Ok(Self {
            encoder,
            seq: 0,
            // 20 ms 立体声 Opus 包远小于 4 KB，留足余量
            packet: vec![0u8; 4096],
        })
    }

    /// 编码一个 20 ms 帧（`FRAME_INTERLEAVED` 个 i16），返回 `(seq, 包)`。
    pub fn encode(&mut self, pcm: &[i16]) -> Result<(u32, Vec<u8>)> {
        if pcm.len() != FRAME_INTERLEAVED {
            bail!(
                "Opus 输入必须是 {FRAME_INTERLEAVED} 个采样，收到 {}",
                pcm.len()
            );
        }
        let len = self
            .encoder
            .encode(pcm, &mut self.packet)
            .map_err(|err| anyhow::anyhow!("Opus 编码失败: {err}"))?;
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        Ok((seq, self.packet[..len].to_vec()))
    }
}

/// 客户端侧 Opus 解码器：输出 48 kHz 立体声 f32（交错）。
pub struct AudioDecoder {
    decoder: audiopus::coder::Decoder,
    pcm: Vec<i16>,
}

impl AudioDecoder {
    pub fn new() -> Result<Self> {
        let decoder = audiopus::coder::Decoder::new(
            audiopus::SampleRate::Hz48000,
            audiopus::Channels::Stereo,
        )
        .context("创建 Opus 解码器失败")?;
        Ok(Self {
            decoder,
            pcm: vec![0i16; FRAME_INTERLEAVED],
        })
    }

    /// 解码一个 Opus 包；包损坏时返回错误（调用方跳过该包）。
    pub fn decode(&mut self, packet: &[u8]) -> Result<Vec<f32>> {
        if packet.is_empty() {
            bail!("空 Opus 包");
        }
        let frames = self
            .decoder
            .decode(Some(packet), &mut self.pcm[..], false)
            .map_err(|err| anyhow::anyhow!("Opus 解码失败: {err}"))?;
        // libopus 返回每声道采样数，转换为交错采样数
        let interleaved = (frames * CHANNELS).min(FRAME_INTERLEAVED);
        Ok(self.pcm[..interleaved]
            .iter()
            .map(|sample| *sample as f32 / 32768.0)
            .collect())
    }
}

/// 立体声线性重采样器（输入固定 48 kHz 交错 f32）。
pub struct StereoResampler {
    step: f64,
    position: f64,
    previous: [f32; 2],
    started: bool,
}

impl StereoResampler {
    pub fn new(out_rate: u32) -> Self {
        let out_rate = out_rate.max(1);
        Self {
            step: SAMPLE_RATE as f64 / out_rate as f64,
            position: 0.0,
            previous: [0.0; 2],
            started: false,
        }
    }

    /// 重采样一批交错立体声采样，追加到 `out`。
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if (self.step - 1.0).abs() < f64::EPSILON {
            let usable = input.len() / CHANNELS * CHANNELS;
            out.extend_from_slice(&input[..usable]);
            return;
        }
        for frame in input.chunks_exact(CHANNELS) {
            let current = [frame[0], frame[1]];
            if !self.started {
                self.previous = current;
                self.started = true;
            }
            while self.position < 1.0 {
                let t = self.position as f32;
                for (previous, current_sample) in self.previous.iter().zip(current.iter()) {
                    out.push(*previous + (*current_sample - *previous) * t);
                }
                self.position += self.step;
            }
            self.position -= 1.0;
            self.previous = current;
        }
    }
}

/// cpal 播放端：持有输出流与环形缓冲，流在 `AudioPlayer` 存活期间持续播放。
pub struct AudioPlayer {
    _stream: cpal::Stream,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    resampler: StereoResampler,
    channels: usize,
    max_samples: usize,
}

impl AudioPlayer {
    /// 打开默认输出设备并启动播放流。
    pub fn start() -> Result<Self> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("没有可用的默认音频输出设备")?;
        let config = device
            .default_output_config()
            .context("读取默认音频输出配置失败")?;
        let sample_rate = config.sample_rate();
        let channels = config.channels() as usize;
        let buffer: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::new()));
        let max_samples = sample_rate as usize * channels * 2;

        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                build_output::<f32>(&device, &config, Arc::clone(&buffer), channels)?
            }
            cpal::SampleFormat::I16 => {
                build_output::<i16>(&device, &config, Arc::clone(&buffer), channels)?
            }
            cpal::SampleFormat::U16 => {
                build_output::<u16>(&device, &config, Arc::clone(&buffer), channels)?
            }
            other => bail!("暂不支持默认输出设备的采样格式 {other:?}"),
        };
        stream.play().context("启动音频播放流失败")?;
        Ok(Self {
            _stream: stream,
            buffer,
            resampler: StereoResampler::new(sample_rate),
            channels,
            max_samples,
        })
    }

    /// 写入一包解码后的 48 kHz 立体声 f32；缓冲区满时丢弃最旧数据。
    pub fn push(&mut self, pcm48: &[f32]) {
        let mut resampled = Vec::with_capacity(pcm48.len() * 2);
        self.resampler.push(pcm48, &mut resampled);
        let Ok(mut buffer) = self.buffer.lock() else {
            return;
        };
        for frame in resampled.chunks_exact(CHANNELS) {
            match self.channels {
                1 => buffer.push_back((frame[0] + frame[1]) * 0.5),
                2 => {
                    buffer.push_back(frame[0]);
                    buffer.push_back(frame[1]);
                }
                other => {
                    buffer.push_back(frame[0]);
                    buffer.push_back(frame[1]);
                    for _ in 2..other {
                        buffer.push_back(0.0);
                    }
                }
            }
        }
        while buffer.len() > self.max_samples {
            buffer.pop_front();
        }
    }
}

fn build_output<T>(
    device: &cpal::Device,
    config: &cpal::SupportedStreamConfig,
    buffer: Arc<Mutex<VecDeque<f32>>>,
    channels: usize,
) -> Result<cpal::Stream>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    use cpal::traits::DeviceTrait;

    let stream_config: cpal::StreamConfig = (*config).into();
    let stream = device.build_output_stream(
        stream_config,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut buffer = match buffer.lock() {
                Ok(buffer) => buffer,
                Err(_) => return,
            };
            for frame in data.chunks_mut(channels) {
                for sample in frame.iter_mut() {
                    let value = buffer.pop_front().unwrap_or(0.0);
                    *sample = T::from_sample(value);
                }
            }
        },
        move |err: cpal::Error| {
            eprintln!("[audio] 播放流错误: {err}");
        },
        None,
    )?;
    Ok(stream)
}

/// 主机侧：启动系统声音回环采集线程，把 Opus 包送入 `tx`（容量满时丢包）。
///
/// `stop` 置位后线程在数百毫秒内退出；`enabled` 为运行时开关，关闭时持续丢弃采集数据
/// （不编码/不发送，也不累积延迟）。仅 Windows 支持回环采集。
pub fn spawn_capture(
    tx: tokio::sync::mpsc::Sender<(u32, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    bitrate_kbps: u32,
    enabled: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>> {
    #[cfg(windows)]
    {
        thread::Builder::new()
            .name("opendesk-audio-capture".into())
            .spawn(move || {
                if let Err(err) = capture_loop(tx, stop, bitrate_kbps, enabled) {
                    eprintln!("[audio] 系统声音采集失败（会话继续，无音频）: {err:#}");
                }
            })
            .context("无法创建音频采集线程")
    }
    #[cfg(not(windows))]
    {
        let _ = (tx, stop, bitrate_kbps, enabled);
        bail!("系统声音回环采集目前仅支持 Windows")
    }
}

#[cfg(windows)]
fn capture_loop(
    tx: tokio::sync::mpsc::Sender<(u32, Vec<u8>)>,
    stop: Arc<AtomicBool>,
    bitrate_kbps: u32,
    enabled: Arc<AtomicBool>,
) -> Result<()> {
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

    let _ = initialize_mta();
    // 渲染端点 + Direction::Capture = 系统声音回环；共享模式自动重采样到 48 kHz/16 bit/立体声
    let mut client = AudioClient::new_default_device_client(Direction::Render)
        .context("打开默认音频渲染设备失败")?;
    let format = WaveFormat::new(
        16,
        16,
        SampleType::Int,
        SAMPLE_RATE as usize,
        CHANNELS,
        None,
    );
    let (default_period, _min_period) =
        client.get_device_period().context("读取音频设备周期失败")?;
    let mode = StreamMode::PollingShared {
        autoconvert: true,
        buffer_duration_hns: default_period,
    };
    client
        .initialize_client(&format, Direction::Capture, mode, None)
        .context("初始化系统声音回环采集失败（可能没有可用播放设备）")?;
    let capture = client
        .get_audiocaptureclient()
        .context("获取音频采集客户端失败")?;
    client.start_stream().context("启动系统声音采集失败")?;

    let mut encoder = AudioEncoder::new(bitrate_kbps)?;
    let mut queue: VecDeque<u8> = VecDeque::with_capacity(64 * 1024);
    let mut pcm: Vec<i16> = Vec::with_capacity(FRAME_INTERLEAVED * 4);

    while !stop.load(Ordering::Relaxed) {
        capture
            .read_from_device_to_deque(&mut queue)
            .context("读取系统声音失败")?;
        let bytes: Vec<u8> = queue.drain(..).collect();
        if !enabled.load(Ordering::Relaxed) {
            // 运行时静音：丢弃已采集数据，避免恢复时把积压音频一次性发出
            pcm.clear();
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        // 把字节流转换为 i16 交错采样
        pcm.extend(
            bytes
                .chunks_exact(2)
                .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]])),
        );
        while pcm.len() >= FRAME_INTERLEAVED {
            let frame: Vec<i16> = pcm.drain(..FRAME_INTERLEAVED).collect();
            match encoder.encode(&frame) {
                Ok((seq, data)) => {
                    // 拥塞时丢弃该包（音频可容忍丢包，不阻塞采集）
                    let _ = tx.try_send((seq, data));
                }
                Err(err) => eprintln!("[audio] 编码失败: {err:#}"),
            }
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = client.stop_stream();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frames: usize) -> Vec<i16> {
        let mut pcm = Vec::with_capacity(frames * CHANNELS);
        for i in 0..frames {
            let value = (i as f32 * 0.05).sin() * 8000.0;
            pcm.push(value as i16);
            pcm.push(value as i16);
        }
        pcm
    }

    #[test]
    fn opus_roundtrip_produces_audio() {
        let mut encoder = AudioEncoder::new(48).unwrap();
        let (seq, packet) = encoder.encode(&sine(FRAME_SAMPLES)).unwrap();
        assert_eq!(seq, 0);
        assert!(!packet.is_empty(), "Opus 包不应为空");

        let mut decoder = AudioDecoder::new().unwrap();
        let pcm = decoder.decode(&packet).unwrap();
        assert_eq!(pcm.len(), FRAME_INTERLEAVED);
        let energy: f32 = pcm.iter().map(|sample| sample.abs()).sum();
        assert!(energy > 1.0, "解码输出应有声音能量，实际 {energy}");
    }

    #[test]
    fn resampler_identity_and_downsample() {
        let input: Vec<f32> = (0..1920).map(|i| (i as f32 * 0.01).sin()).collect();

        let mut same = StereoResampler::new(SAMPLE_RATE);
        let mut out = Vec::new();
        same.push(&input, &mut out);
        assert_eq!(out, input);

        let mut half = StereoResampler::new(SAMPLE_RATE / 2);
        let mut out = Vec::new();
        half.push(&input, &mut out);
        // 48 kHz → 24 kHz：20 ms 输入应有 480 帧输出（960 帧的一半），容差 2 帧
        let frames = out.len() / CHANNELS;
        assert!(
            (frames as i64 - 480).abs() <= 2,
            "期望约 480 帧，实际 {frames}"
        );
    }

    #[test]
    fn decoder_rejects_empty_packet() {
        let mut decoder = AudioDecoder::new().unwrap();
        assert!(decoder.decode(&[]).is_err());
    }
}
