//! JPEG 编码：缩放 + 横向条纹并行编码 + 质量可配。
//!
//! 单线程 JPEG 编码在 1920×1200 的高频画面下约 25 MPix/s（≈96 ms/帧），
//! 无法达到 M1 的 20 fps。这里把一帧切成若干条水平带并行编码，
//! 解码端按 `y` 偏移拼回整帧；条纹之间互不依赖，质量参数一致。

use std::time::Instant;

use anyhow::{Context, Result};
use image::{ImageEncoder, RgbImage, RgbaImage, codecs::jpeg::JpegEncoder, imageops::FilterType};

use crate::capture::Frame;

/// 一条水平带的 JPEG 数据。
pub struct EncodedStrip {
    /// 该带在整帧中的起始行
    pub y: u32,
    pub height: u32,
    pub data: Vec<u8>,
    /// RGBA→RGB 转换耗时（诊断用）
    pub convert_ms: f32,
    /// JPEG 压缩耗时（诊断用）
    pub jpeg_ms: f32,
}

/// 编码完成的一帧（由若干条纹组成）。
pub struct EncodedFrame {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub strips: Vec<EncodedStrip>,
    pub captured_at: Instant,
    pub capture_ms: f32,
    pub encode_ms: f32,
}

impl EncodedFrame {
    pub fn jpeg_len(&self) -> usize {
        self.strips.iter().map(|s| s.data.len()).sum()
    }
}

/// 将 RGBA 帧缩放（可选）并按条纹并行编码为 JPEG。
///
/// `max_width` 为 0 表示不缩放；`quality` 取值 1..=100；
/// `strips` 为 1 时退化为整帧单线程编码。
pub fn encode(frame: Frame, max_width: u32, quality: u8, strips: usize) -> Result<EncodedFrame> {
    let started = Instant::now();
    let quality = quality.clamp(1, 100);

    let rgba = RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
        .context("RGBA 缓冲区与尺寸不匹配")?;

    let (width, height) = if max_width > 0 && rgba.width() > max_width {
        let scale = max_width as f32 / rgba.width() as f32;
        (
            max_width,
            ((rgba.height() as f32 * scale).round() as u32).max(1),
        )
    } else {
        (rgba.width(), rgba.height())
    };

    let resize_started = Instant::now();
    let resized = if (width, height) == rgba.dimensions() {
        rgba
    } else {
        image::imageops::resize(&rgba, width, height, FilterType::Triangle)
    };
    let resize_ms = resize_started.elapsed().as_secs_f32() * 1000.0;

    let strips = strips.clamp(1, 16) as u32;
    let band_height = height.div_ceil(strips).max(1);
    let ranges: Vec<(u32, u32)> = (0..strips)
        .map(|i| {
            let y = i * band_height;
            let h = band_height.min(height.saturating_sub(y));
            (y, h)
        })
        .filter(|(_, h)| *h > 0)
        .collect();

    let encoded: Result<Vec<EncodedStrip>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(ranges.len());
        for &(y, h) in &ranges {
            let image = &resized;
            handles.push(scope.spawn(move || encode_strip(image, y, h, quality)));
        }
        handles
            .into_iter()
            .map(|handle| match handle.join() {
                Ok(result) => result,
                Err(_) => anyhow::bail!("编码线程 panic"),
            })
            .collect()
    });

    let encoded = encoded?;
    if std::env::var_os("OPENDESK_TRACE").is_some() && frame.id < 8 {
        let convert: f32 = encoded.iter().map(|s| s.convert_ms).sum();
        let jpeg: f32 = encoded.iter().map(|s| s.jpeg_ms).sum();
        let slowest = encoded
            .iter()
            .map(|s| s.convert_ms + s.jpeg_ms)
            .fold(0.0, f32::max);
        eprintln!(
            "encode trace id={} {}x{} strips={} resize={:.1}ms convert(sum)={:.1}ms jpeg(sum)={:.1}ms slowest_strip={:.1}ms",
            frame.id,
            width,
            height,
            encoded.len(),
            resize_ms,
            convert,
            jpeg,
            slowest
        );
    }

    Ok(EncodedFrame {
        id: frame.id,
        width,
        height,
        strips: encoded,
        captured_at: frame.captured_at,
        capture_ms: frame.capture_ms,
        encode_ms: started.elapsed().as_secs_f32() * 1000.0,
    })
}

fn encode_strip(image: &RgbaImage, y: u32, height: u32, quality: u8) -> Result<EncodedStrip> {
    let convert_started = Instant::now();
    let width = image.width();
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for row in y..y + height {
        for x in 0..width {
            let pixel = image.get_pixel(x, row);
            rgb.extend_from_slice(&pixel.0[..3]);
        }
    }
    let convert_ms = convert_started.elapsed().as_secs_f32() * 1000.0;
    let rgb = RgbImage::from_raw(width, height, rgb).context("RGB 缓冲区与尺寸不匹配")?;

    let jpeg_started = Instant::now();
    let mut data = Vec::new();
    let encoder = JpegEncoder::new_with_quality(&mut data, quality);
    encoder.write_image(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )?;

    Ok(EncodedStrip {
        y,
        height,
        data,
        convert_ms,
        jpeg_ms: jpeg_started.elapsed().as_secs_f32() * 1000.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{FrameSource, TestPatternSource};

    #[test]
    fn encode_scales_and_quality() {
        let mut src = TestPatternSource::new(320, 180);
        let frame = src.next_frame().unwrap();

        let full = encode(frame, 0, 70, 4).unwrap();
        assert_eq!((full.width, full.height), (320, 180));
        assert_eq!(full.strips.len(), 4);
        assert!(full.strips[0].y == 0);
        assert!(
            full.strips
                .iter()
                .all(|s| s.data.starts_with(&[0xFF, 0xD8])),
            "每条带都应是 JPEG 数据"
        );
        assert!(full.encode_ms >= 0.0);
        assert_eq!(
            full.strips.iter().map(|s| s.height).sum::<u32>(),
            full.height
        );

        let mut src = TestPatternSource::new(320, 180);
        let frame = src.next_frame().unwrap();
        let scaled = encode(frame, 160, 70, 4).unwrap();
        assert_eq!((scaled.width, scaled.height), (160, 90));

        let mut src = TestPatternSource::new(320, 180);
        let frame = src.next_frame().unwrap();
        let low = encode(frame, 0, 20, 4).unwrap();
        let mut src = TestPatternSource::new(320, 180);
        let frame = src.next_frame().unwrap();
        let high = encode(frame, 0, 95, 4).unwrap();
        assert!(low.jpeg_len() < high.jpeg_len(), "低质量应更小");

        // 单条纹应与多条纹解码结果尺寸一致，覆盖 strips=1 的退化路径
        let mut src = TestPatternSource::new(320, 180);
        let frame = src.next_frame().unwrap();
        let single = encode(frame, 0, 70, 1).unwrap();
        assert_eq!(single.strips.len(), 1);
    }
}
