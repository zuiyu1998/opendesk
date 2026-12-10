//! JPEG 解码：把条纹拼回整帧 RGBA，供 Bevy 更新纹理。

use std::time::Instant;

use anyhow::{Context, Result};
use image::ImageFormat;

use crate::encode::EncodedFrame;

/// 解码完成、可直接上传纹理的帧。
pub struct DecodedFrame {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 从捕获到解码完成的耗时（不含后续渲染）
    pub latency_ms: f32,
    pub capture_ms: f32,
    pub encode_ms: f32,
    pub decode_ms: f32,
    pub jpeg_len: usize,
}

pub fn decode(frame: EncodedFrame) -> Result<DecodedFrame> {
    let started = Instant::now();
    let width = frame.width;
    let height = frame.height;
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let row_bytes = (width * 4) as usize;

    for strip in &frame.strips {
        let decoded = image::load_from_memory_with_format(&strip.data, ImageFormat::Jpeg)
            .context("JPEG 解码失败")?
            .to_rgba8();
        if decoded.width() != width || decoded.height() != strip.height {
            anyhow::bail!(
                "条纹尺寸 {}x{} 与预期 {}x{} 不一致",
                decoded.width(),
                decoded.height(),
                width,
                strip.height
            );
        }
        let src = decoded.as_raw();
        for row in 0..strip.height as usize {
            let dst_start = (strip.y as usize + row) * row_bytes;
            let dst_end = dst_start + row_bytes;
            rgba[dst_start..dst_end].copy_from_slice(&src[row * row_bytes..(row + 1) * row_bytes]);
        }
    }

    Ok(DecodedFrame {
        id: frame.id,
        width,
        height,
        rgba,
        latency_ms: frame.captured_at.elapsed().as_secs_f32() * 1000.0,
        capture_ms: frame.capture_ms,
        encode_ms: frame.encode_ms,
        decode_ms: started.elapsed().as_secs_f32() * 1000.0,
        jpeg_len: frame.jpeg_len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{FrameSource, TestPatternSource};
    use crate::encode::encode;

    #[test]
    fn encode_decode_roundtrip() {
        let mut src = TestPatternSource::new(200, 100);
        let frame = src.next_frame().unwrap();
        let original = frame.rgba.clone();
        let encoded = encode(frame, 0, 70, 4).unwrap();
        let jpeg_len = encoded.jpeg_len();
        let decoded = decode(encoded).unwrap();
        assert_eq!((decoded.width, decoded.height), (200, 100));
        assert_eq!(decoded.rgba.len(), 200 * 100 * 4);
        assert_eq!(decoded.jpeg_len, jpeg_len);
        assert!(decoded.latency_ms >= 0.0);
        assert!(
            decoded.rgba.chunks_exact(4).any(|px| px[..3] != [0, 0, 0]),
            "解码结果不应全黑"
        );
        // 条纹拼合后不应留下未填充的整行（检查底部若干像素非全零）
        let tail = &decoded.rgba[decoded.rgba.len() - 400..];
        assert!(tail.iter().any(|&b| b != 0), "尾部条纹未被拼入");
        assert_eq!(original.len(), decoded.rgba.len());
    }
}
