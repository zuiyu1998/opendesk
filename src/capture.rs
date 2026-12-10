//! 画面采集抽象：帧源统一为 RGBA 帧，供编码线程消费。
//!
//! M1 提供两种实现：
//! - [`TestPatternSource`]：合成画面，用于无屏幕环境与自动化验证；
//! - [`ScreenSource`]：Windows GDI 抓取主显示器，用于本机回环。

use std::time::Instant;

use anyhow::{Result, bail};

/// 一帧原始画面（RGBA8，行优先）。
pub struct Frame {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub captured_at: Instant,
    /// 本次采集耗时（抓屏 + 像素格式转换）
    pub capture_ms: f32,
}

/// 帧源：每次调用返回一帧，内部维护 frame id。
pub trait FrameSource: Send {
    fn next_frame(&mut self) -> Result<Frame>;
}

#[derive(Debug, Clone, Copy)]
pub enum SourceKind {
    /// 合成图案
    TestPattern,
    /// 指定显示器；M1 只支持 0（主显示器）
    Display(u32),
}

/// 打开帧源。`max_width` 为 0 表示不缩放；
/// 屏幕捕获会在 GDI 抓屏时直接缩放到目标宽度，避免后续再做一次大图缩放。
pub fn open(kind: SourceKind, max_width: u32) -> Result<Box<dyn FrameSource>> {
    match kind {
        SourceKind::TestPattern => Ok(Box::new(TestPatternSource::new(1280, 720))),
        SourceKind::Display(index) => {
            if index != 0 {
                bail!("M1 只支持主显示器（--display 0），收到 --display {index}");
            }
            open_screen(max_width)
        }
    }
}

/// 声明进程 DPI 感知，避免 GDI 抓屏在缩放显示下拿到虚拟化的低分辨率画面。
///
/// 必须在任何抓屏之前调用；已设置过时失败可忽略。非 Windows 平台为空操作。
pub fn init_process_dpi_awareness() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
        };
        // SAFETY: 仅设置进程级 DPI 策略，无内存副作用；已设置过时返回失败，忽略即可。
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// 合成画面：渐变 + 移动色块 + 帧号网格，便于肉眼判断画面是否在动。
pub struct TestPatternSource {
    width: u32,
    height: u32,
    next_id: u32,
    pixels: Vec<u8>,
}

impl TestPatternSource {
    pub fn new(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            next_id: 0,
            pixels: vec![0; (width * height * 4) as usize],
        }
    }
}

impl FrameSource for TestPatternSource {
    fn next_frame(&mut self) -> Result<Frame> {
        let started = Instant::now();
        let phase = (self.next_id as f32 * 0.05).sin() * 0.5 + 0.5;
        let w = self.width;
        let h = self.height;
        for y in 0..h {
            let gy = y as f32 / h as f32;
            for x in 0..w {
                let gx = x as f32 / w as f32;
                let i = ((y * w + x) * 4) as usize;
                // 底部渐变 + 横向扫描条 + 棋盘格，保证每帧都有明显变化
                let rgb = if (x / 64) % 2 == 0 && (y / 64) % 2 == 0 {
                    [230u8, 60, 90]
                } else {
                    let scan = ((gx * 3.0 + phase).fract() * 40.0) as u8;
                    [
                        (gx * 255.0) as u8,
                        (gy * 255.0) as u8,
                        (128.0 + scan as f32) as u8,
                    ]
                };
                self.pixels[i] = rgb[0];
                self.pixels[i + 1] = rgb[1];
                self.pixels[i + 2] = rgb[2];
                self.pixels[i + 3] = 255;
            }
        }
        let frame = Frame {
            id: self.next_id,
            width: w,
            height: h,
            rgba: std::mem::take(&mut self.pixels),
            captured_at: Instant::now(),
            capture_ms: started.elapsed().as_secs_f32() * 1000.0,
        };
        self.pixels = vec![0; (w * h * 4) as usize];
        self.next_id = self.next_id.wrapping_add(1);
        Ok(frame)
    }
}

#[cfg(windows)]
fn open_screen(max_width: u32) -> Result<Box<dyn FrameSource>> {
    Ok(Box::new(screen::ScreenSource::new(max_width)?))
}

#[cfg(windows)]
mod screen {
    use std::ffi::c_void;
    use std::time::Instant;

    use anyhow::{Result, anyhow, bail};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, CreateCompatibleBitmap, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDC, GetDIBits, HALFTONE, HDC, ReleaseDC, SRCCOPY, SelectObject,
        SetStretchBltMode, StretchBlt,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

    use super::{Frame, FrameSource};

    /// 通过 GDI 抓取主显示器，并在抓屏时用 `StretchBlt` 直接缩放到目标尺寸。
    /// 句柄与缓冲区在构造时创建，逐帧复用。
    pub struct ScreenSource {
        /// 抓取目标宽度（缩放后）
        width: u32,
        /// 抓取目标高度（缩放后）
        height: u32,
        screen_w: u32,
        screen_h: u32,
        screen_dc: HDC,
        mem_dc: HDC,
        bitmap: *mut c_void,
        old_bitmap: *mut c_void,
        buffer: Vec<u8>,
        next_id: u32,
    }

    // GDI 句柄只在该结构体内使用；帧源由单一采集线程持有。
    unsafe impl Send for ScreenSource {}

    impl ScreenSource {
        pub fn new(max_width: u32) -> Result<Self> {
            // SAFETY: 查询只读的系统度量。
            let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
            if w <= 0 || h <= 0 {
                bail!("无法获取主显示器尺寸（{w}x{h}）");
            }
            let screen_w = w as u32;
            let screen_h = h as u32;
            let (width, height) = if max_width > 0 && screen_w > max_width {
                let scale = max_width as f32 / screen_w as f32;
                (max_width, ((screen_h as f32 * scale).round() as u32).max(1))
            } else {
                (screen_w, screen_h)
            };

            // SAFETY: 句柄成对创建，失败路径已检查；Drop 中释放。
            unsafe {
                let screen_dc = GetDC(std::ptr::null_mut());
                if screen_dc.is_null() {
                    return Err(anyhow!("GetDC 失败"));
                }
                let mem_dc = CreateCompatibleDC(screen_dc);
                if mem_dc.is_null() {
                    ReleaseDC(std::ptr::null_mut(), screen_dc);
                    return Err(anyhow!("CreateCompatibleDC 失败"));
                }
                let bitmap = CreateCompatibleBitmap(screen_dc, width as i32, height as i32);
                if bitmap.is_null() {
                    DeleteDC(mem_dc);
                    ReleaseDC(std::ptr::null_mut(), screen_dc);
                    return Err(anyhow!("CreateCompatibleBitmap 失败"));
                }
                let old_bitmap = SelectObject(mem_dc, bitmap);
                // 半色调拉伸，质量优于逐像素丢弃
                SetStretchBltMode(mem_dc, HALFTONE);
                Ok(Self {
                    width,
                    height,
                    screen_w,
                    screen_h,
                    screen_dc,
                    mem_dc,
                    bitmap,
                    old_bitmap,
                    buffer: vec![0; (width * height * 4) as usize],
                    next_id: 0,
                })
            }
        }

        fn grab(&mut self) -> Result<()> {
            // SAFETY: 所有句柄由 new() 创建，buffer 长度与位图尺寸一致。
            unsafe {
                let ok = StretchBlt(
                    self.mem_dc,
                    0,
                    0,
                    self.width as i32,
                    self.height as i32,
                    self.screen_dc,
                    0,
                    0,
                    self.screen_w as i32,
                    self.screen_h as i32,
                    SRCCOPY,
                );
                if ok == 0 {
                    bail!("StretchBlt 抓屏失败");
                }

                let mut bmi: BITMAPINFO = std::mem::zeroed();
                bmi.bmiHeader.biSize = std::mem::size_of_val(&bmi.bmiHeader) as u32;
                bmi.bmiHeader.biWidth = self.width as i32;
                // 负高度表示自上而下存储，省去手动翻转
                bmi.bmiHeader.biHeight = -(self.height as i32);
                bmi.bmiHeader.biPlanes = 1;
                bmi.bmiHeader.biBitCount = 32;
                bmi.bmiHeader.biCompression = BI_RGB;
                bmi.bmiHeader.biSizeImage = self.buffer.len() as u32;

                let rows = GetDIBits(
                    self.mem_dc,
                    self.bitmap,
                    0,
                    self.height,
                    self.buffer.as_mut_ptr().cast(),
                    &mut bmi,
                    DIB_RGB_COLORS,
                );
                if rows == 0 {
                    bail!("GetDIBits 失败");
                }

                // GDI 输出 BGRA，转为 RGBA 供 image 编码
                self.buffer.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
            }
            Ok(())
        }
    }

    impl FrameSource for ScreenSource {
        fn next_frame(&mut self) -> Result<Frame> {
            let started = Instant::now();
            self.grab()?;
            let frame = Frame {
                id: self.next_id,
                width: self.width,
                height: self.height,
                rgba: std::mem::take(&mut self.buffer),
                captured_at: Instant::now(),
                capture_ms: started.elapsed().as_secs_f32() * 1000.0,
            };
            self.buffer = vec![0; (self.width * self.height * 4) as usize];
            self.next_id = self.next_id.wrapping_add(1);
            Ok(frame)
        }
    }

    impl Drop for ScreenSource {
        fn drop(&mut self) {
            // SAFETY: 句柄由 Self 独占持有，Drop 只执行一次。
            unsafe {
                if !self.old_bitmap.is_null() {
                    SelectObject(self.mem_dc, self.old_bitmap);
                }
                if !self.bitmap.is_null() {
                    DeleteObject(self.bitmap);
                }
                if !self.mem_dc.is_null() {
                    DeleteDC(self.mem_dc);
                }
                if !self.screen_dc.is_null() {
                    ReleaseDC(std::ptr::null_mut(), self.screen_dc);
                }
            }
        }
    }
}

#[cfg(not(windows))]
fn open_screen(_max_width: u32) -> Result<Box<dyn FrameSource>> {
    bail!("屏幕捕获目前仅支持 Windows（M1）；请使用 --test-pattern 运行合成画面")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pattern_dims_and_ids() {
        let mut src = TestPatternSource::new(128, 64);
        let a = src.next_frame().unwrap();
        let b = src.next_frame().unwrap();
        assert_eq!((a.width, a.height), (128, 64));
        assert_eq!(a.rgba.len(), 128 * 64 * 4);
        assert_eq!(a.id, 0);
        assert_eq!(b.id, 1);
        assert!(a.rgba != b.rgba, "合成画面应逐帧变化");
    }
}
