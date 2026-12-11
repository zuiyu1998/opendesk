//! 输入注入：把协议输入事件落到本机操作系统。
//!
//! 设计稿计划使用 `enigo`，但当前环境无法获取该依赖，Windows 下直接用
//! `SendInput`（`windows-sys`）实现；非 Windows 或 `inject=false` 时退化为
//! 计数用的空实现（集成测试与无副作用验证使用）。

use crate::protocol::{InputEvent, Key};

/// 输入注入接口，便于测试替换。
pub trait InputSink: Send {
    fn apply(&mut self, event: &InputEvent);
    /// 释放所有按下的键与鼠标键，避免会话结束时按键卡住。
    fn release_all(&mut self);
    /// 已处理的事件数（诊断用）。
    fn applied(&self) -> u64 {
        0
    }
}

/// 创建注入器；`enabled=false` 时返回空实现。
pub fn open(enabled: bool) -> Box<dyn InputSink> {
    if !enabled {
        return Box::new(NullSink::default());
    }
    #[cfg(windows)]
    {
        Box::new(windows_impl::WindowsInjector::default())
    }
    #[cfg(not(windows))]
    {
        Box::new(NullSink::default())
    }
}

/// 空实现：只计数，不触碰系统。
#[derive(Default)]
pub struct NullSink {
    count: u64,
}

impl InputSink for NullSink {
    fn apply(&mut self, _event: &InputEvent) {
        self.count += 1;
    }
    fn release_all(&mut self) {}
    fn applied(&self) -> u64 {
        self.count
    }
}

/// 按键 → Windows 扫描码（Set 1）与是否扩展键。纯函数，便于测试。
pub fn scan_code(key: Key) -> Option<(u16, bool)> {
    let plain = |code: u16| Some((code, false));
    let extended = |code: u16| Some((code, true));
    match key {
        Key::A => plain(0x1E),
        Key::B => plain(0x30),
        Key::C => plain(0x2E),
        Key::D => plain(0x20),
        Key::E => plain(0x12),
        Key::F => plain(0x21),
        Key::G => plain(0x22),
        Key::H => plain(0x23),
        Key::I => plain(0x17),
        Key::J => plain(0x24),
        Key::K => plain(0x25),
        Key::L => plain(0x26),
        Key::M => plain(0x32),
        Key::N => plain(0x31),
        Key::O => plain(0x18),
        Key::P => plain(0x19),
        Key::Q => plain(0x10),
        Key::R => plain(0x13),
        Key::S => plain(0x1F),
        Key::T => plain(0x14),
        Key::U => plain(0x16),
        Key::V => plain(0x2F),
        Key::W => plain(0x11),
        Key::X => plain(0x2D),
        Key::Y => plain(0x15),
        Key::Z => plain(0x2C),
        Key::Digit1 => plain(0x02),
        Key::Digit2 => plain(0x03),
        Key::Digit3 => plain(0x04),
        Key::Digit4 => plain(0x05),
        Key::Digit5 => plain(0x06),
        Key::Digit6 => plain(0x07),
        Key::Digit7 => plain(0x08),
        Key::Digit8 => plain(0x09),
        Key::Digit9 => plain(0x0A),
        Key::Digit0 => plain(0x0B),
        Key::F1 => plain(0x3B),
        Key::F2 => plain(0x3C),
        Key::F3 => plain(0x3D),
        Key::F4 => plain(0x3E),
        Key::F5 => plain(0x3F),
        Key::F6 => plain(0x40),
        Key::F7 => plain(0x41),
        Key::F8 => plain(0x42),
        Key::F9 => plain(0x43),
        Key::F10 => plain(0x44),
        Key::F11 => plain(0x57),
        Key::F12 => plain(0x58),
        Key::Escape => plain(0x01),
        Key::Tab => plain(0x0F),
        Key::Backspace => plain(0x0E),
        Key::Enter => plain(0x1C),
        Key::Space => plain(0x39),
        Key::ShiftLeft => plain(0x2A),
        Key::ShiftRight => plain(0x36),
        Key::ControlLeft => plain(0x1D),
        Key::ControlRight => extended(0x1D),
        Key::AltLeft => plain(0x38),
        Key::AltRight => extended(0x38),
        Key::MetaLeft => extended(0x5B),
        Key::MetaRight => extended(0x5C),
        Key::ArrowUp => extended(0x48),
        Key::ArrowDown => extended(0x50),
        Key::ArrowLeft => extended(0x4B),
        Key::ArrowRight => extended(0x4D),
        Key::Home => extended(0x47),
        Key::End => extended(0x4F),
        Key::PageUp => extended(0x49),
        Key::PageDown => extended(0x51),
        Key::Insert => extended(0x52),
        Key::Delete => extended(0x53),
        Key::CapsLock => plain(0x3A),
        Key::Minus => plain(0x0C),
        Key::Equal => plain(0x0D),
        Key::BracketLeft => plain(0x1A),
        Key::BracketRight => plain(0x1B),
        Key::Backslash => plain(0x2B),
        Key::Semicolon => plain(0x27),
        Key::Quote => plain(0x28),
        Key::Comma => plain(0x33),
        Key::Period => plain(0x34),
        Key::Slash => plain(0x35),
        Key::Backquote => plain(0x29),
        Key::PrintScreen => extended(0x37),
        Key::ScrollLock => plain(0x46),
        Key::Pause => plain(0x45),
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashSet;

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
        MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
        MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, SendInput,
    };

    use crate::protocol::{InputEvent, MouseButton};

    use super::{InputSink, scan_code};

    /// 滚轮一格对应的增量（winuser.h 中的 WHEEL_DELTA）。
    const WHEEL_DELTA: i32 = 120;
    /// 鼠标侧键编号（winuser.h 中的 XBUTTON1/XBUTTON2）。
    const XBUTTON1: i32 = 0x0001;
    const XBUTTON2: i32 = 0x0002;

    #[derive(Default)]
    pub struct WindowsInjector {
        keys: HashSet<(u16, bool)>,
        buttons: HashSet<MouseButton>,
        applied: u64,
    }

    impl InputSink for WindowsInjector {
        fn apply(&mut self, event: &InputEvent) {
            match event {
                InputEvent::MouseMove { x, y } => {
                    send_absolute_move(*x, *y);
                }
                InputEvent::MouseButton {
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    send_absolute_move(*x, *y);
                    if *pressed {
                        self.buttons.insert(*button);
                        send_button(*button, true);
                    } else {
                        self.buttons.remove(button);
                        send_button(*button, false);
                    }
                }
                InputEvent::Wheel { dx, dy } => {
                    if *dy != 0.0 {
                        send_mouse(MOUSEEVENTF_WHEEL, 0, 0, (*dy * WHEEL_DELTA as f32) as i32);
                    }
                    if *dx != 0.0 {
                        send_mouse(MOUSEEVENTF_HWHEEL, 0, 0, (*dx * WHEEL_DELTA as f32) as i32);
                    }
                }
                InputEvent::Key { key, pressed } => {
                    if let Some((scan, extended)) = scan_code(*key) {
                        if *pressed {
                            self.keys.insert((scan, extended));
                        } else {
                            self.keys.remove(&(scan, extended));
                        }
                        send_key(scan, extended, !*pressed);
                    }
                }
                InputEvent::ReleaseAll => self.release_all(),
            }
            self.applied += 1;
        }

        fn release_all(&mut self) {
            for (scan, extended) in self.keys.drain() {
                send_key(scan, extended, true);
            }
            for button in self.buttons.drain() {
                send_button(button, false);
            }
        }

        fn applied(&self) -> u64 {
            self.applied
        }
    }

    fn send_absolute_move(x: f32, y: f32) -> bool {
        let dx = (x.clamp(0.0, 1.0) * 65535.0).round() as i32;
        let dy = (y.clamp(0.0, 1.0) * 65535.0).round() as i32;
        send_mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE, dx, dy, 0)
    }

    fn send_button(button: MouseButton, down: bool) -> bool {
        let (flags, data) = match (button, down) {
            (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
            (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
            (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
            (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
            (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
        };
        send_mouse(flags, 0, 0, data)
    }

    fn send_mouse(flags: u32, dx: i32, dy: i32, data: i32) -> bool {
        // SAFETY: INPUT 是 POD 结构，先清零再写入；SendInput 只读取该结构。
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_MOUSE;
        input.Anonymous = INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) == 1 }
    }

    fn send_key(scan: u16, extended: bool, up: bool) -> bool {
        let mut flags = KEYEVENTF_SCANCODE;
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        // SAFETY: INPUT 是 POD 结构，先清零再写入；SendInput 只读取该结构。
        let mut input: INPUT = unsafe { std::mem::zeroed() };
        input.r#type = INPUT_KEYBOARD;
        input.Anonymous = INPUT_0 {
            ki: KEYBDINPUT {
                wVk: 0,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        };
        unsafe { SendInput(1, &input, std::mem::size_of::<INPUT>() as i32) == 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_codes_match_windows_layout() {
        assert_eq!(scan_code(Key::A), Some((0x1E, false)));
        assert_eq!(scan_code(Key::F12), Some((0x58, false)));
        assert_eq!(scan_code(Key::ArrowUp), Some((0x48, true)));
        assert_eq!(scan_code(Key::ControlRight), Some((0x1D, true)));
        assert_eq!(scan_code(Key::MetaLeft), Some((0x5B, true)));
        assert_eq!(scan_code(Key::Pause), Some((0x45, false)));
    }

    #[test]
    fn null_sink_counts_and_never_panics() {
        let mut sink = open(false);
        sink.apply(&InputEvent::MouseMove { x: 0.5, y: 0.5 });
        sink.apply(&InputEvent::Key {
            key: Key::A,
            pressed: true,
        });
        sink.release_all();
        assert_eq!(sink.applied(), 2);
    }
}
