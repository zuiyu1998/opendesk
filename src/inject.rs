//! 输入注入：把协议输入事件落到本机操作系统。
//!
//! 使用 `enigo` 跨平台注入（M4 起替代手写 `SendInput`）；`inject=false` 或
//! 初始化失败时退化为计数用的空实现（集成测试与无副作用验证使用）。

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

/// 创建注入器；`enabled=false` 或后端不可用时返回空实现。
pub fn open(enabled: bool) -> Box<dyn InputSink> {
    if !enabled {
        return Box::new(NullSink::default());
    }
    #[cfg(windows)]
    {
        match windows_impl::EnigoInjector::new() {
            Some(injector) => Box::new(injector),
            None => {
                eprintln!("[inject] enigo 初始化失败，输入注入已禁用");
                Box::new(NullSink::default())
            }
        }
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

/// 协议按键 → enigo 按键（Windows 物理键位）。
#[cfg(windows)]
pub fn key_to_enigo(key: Key) -> Option<enigo::Key> {
    use enigo::Key as EKey;
    Some(match key {
        Key::A => EKey::A,
        Key::B => EKey::B,
        Key::C => EKey::C,
        Key::D => EKey::D,
        Key::E => EKey::E,
        Key::F => EKey::F,
        Key::G => EKey::G,
        Key::H => EKey::H,
        Key::I => EKey::I,
        Key::J => EKey::J,
        Key::K => EKey::K,
        Key::L => EKey::L,
        Key::M => EKey::M,
        Key::N => EKey::N,
        Key::O => EKey::O,
        Key::P => EKey::P,
        Key::Q => EKey::Q,
        Key::R => EKey::R,
        Key::S => EKey::S,
        Key::T => EKey::T,
        Key::U => EKey::U,
        Key::V => EKey::V,
        Key::W => EKey::W,
        Key::X => EKey::X,
        Key::Y => EKey::Y,
        Key::Z => EKey::Z,
        Key::Digit0 => EKey::Num0,
        Key::Digit1 => EKey::Num1,
        Key::Digit2 => EKey::Num2,
        Key::Digit3 => EKey::Num3,
        Key::Digit4 => EKey::Num4,
        Key::Digit5 => EKey::Num5,
        Key::Digit6 => EKey::Num6,
        Key::Digit7 => EKey::Num7,
        Key::Digit8 => EKey::Num8,
        Key::Digit9 => EKey::Num9,
        Key::F1 => EKey::F1,
        Key::F2 => EKey::F2,
        Key::F3 => EKey::F3,
        Key::F4 => EKey::F4,
        Key::F5 => EKey::F5,
        Key::F6 => EKey::F6,
        Key::F7 => EKey::F7,
        Key::F8 => EKey::F8,
        Key::F9 => EKey::F9,
        Key::F10 => EKey::F10,
        Key::F11 => EKey::F11,
        Key::F12 => EKey::F12,
        Key::Escape => EKey::Escape,
        Key::Tab => EKey::Tab,
        Key::Backspace => EKey::Backspace,
        Key::Enter => EKey::Return,
        Key::Space => EKey::Space,
        Key::ShiftLeft => EKey::LShift,
        Key::ShiftRight => EKey::RShift,
        Key::ControlLeft => EKey::LControl,
        Key::ControlRight => EKey::RControl,
        Key::AltLeft => EKey::LMenu,
        Key::AltRight => EKey::RMenu,
        Key::MetaLeft => EKey::LWin,
        Key::MetaRight => EKey::RWin,
        Key::ArrowUp => EKey::UpArrow,
        Key::ArrowDown => EKey::DownArrow,
        Key::ArrowLeft => EKey::LeftArrow,
        Key::ArrowRight => EKey::RightArrow,
        Key::Home => EKey::Home,
        Key::End => EKey::End,
        Key::PageUp => EKey::PageUp,
        Key::PageDown => EKey::PageDown,
        Key::Insert => EKey::Insert,
        Key::Delete => EKey::Delete,
        Key::CapsLock => EKey::CapsLock,
        Key::Minus => EKey::OEMMinus,
        Key::Equal => EKey::OEMPlus,
        Key::BracketLeft => EKey::OEM4,
        Key::BracketRight => EKey::OEM6,
        Key::Backslash => EKey::OEM5,
        Key::Semicolon => EKey::OEM1,
        Key::Quote => EKey::OEM7,
        Key::Comma => EKey::OEMComma,
        Key::Period => EKey::OEMPeriod,
        Key::Slash => EKey::OEM2,
        Key::Backquote => EKey::OEM3,
        Key::PrintScreen => EKey::PrintScr,
        Key::ScrollLock => EKey::Scroll,
        Key::Pause => EKey::Pause,
    })
}

#[cfg(windows)]
mod windows_impl {
    use std::collections::HashSet;

    use enigo::{Axis, Button, Coordinate, Direction, Enigo, Keyboard, Mouse, Settings};

    use crate::protocol::{InputEvent, Key, MouseButton};

    use super::{InputSink, key_to_enigo};

    pub struct EnigoInjector {
        enigo: Enigo,
        keys: HashSet<Key>,
        buttons: HashSet<MouseButton>,
        width: i32,
        height: i32,
        applied: u64,
    }

    impl EnigoInjector {
        pub fn new() -> Option<Self> {
            let _ = enigo::set_dpi_awareness();
            let enigo = Enigo::new(&Settings::default()).ok()?;
            let (width, height) = screen_size();
            Some(Self {
                enigo,
                keys: HashSet::new(),
                buttons: HashSet::new(),
                width,
                height,
                applied: 0,
            })
        }

        fn move_abs(&mut self, x: f32, y: f32) {
            let px = (x.clamp(0.0, 1.0) * (self.width - 1).max(1) as f32).round() as i32;
            let py = (y.clamp(0.0, 1.0) * (self.height - 1).max(1) as f32).round() as i32;
            let _ = self.enigo.move_mouse(px, py, Coordinate::Abs);
        }

        fn button(&mut self, button: MouseButton, pressed: bool) {
            let target = match button {
                MouseButton::Left => Button::Left,
                MouseButton::Right => Button::Right,
                MouseButton::Middle => Button::Middle,
                MouseButton::Back => Button::Back,
                MouseButton::Forward => Button::Forward,
            };
            let direction = if pressed {
                Direction::Press
            } else {
                Direction::Release
            };
            let _ = self.enigo.button(target, direction);
        }
    }

    fn screen_size() -> (i32, i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        // SAFETY: 只读系统度量。
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
    }

    impl InputSink for EnigoInjector {
        fn apply(&mut self, event: &InputEvent) {
            match event {
                InputEvent::MouseMove { x, y } => self.move_abs(*x, *y),
                InputEvent::MouseButton {
                    button,
                    pressed,
                    x,
                    y,
                } => {
                    self.move_abs(*x, *y);
                    if *pressed {
                        self.buttons.insert(*button);
                    } else {
                        self.buttons.remove(button);
                    }
                    self.button(*button, *pressed);
                }
                InputEvent::Wheel { dx, dy } => {
                    if dy.abs() >= 0.5 {
                        let _ = self.enigo.scroll(dy.round() as i32, Axis::Vertical);
                    }
                    if dx.abs() >= 0.5 {
                        let _ = self.enigo.scroll(dx.round() as i32, Axis::Horizontal);
                    }
                }
                InputEvent::Key { key, pressed } => {
                    if let Some(target) = key_to_enigo(*key) {
                        if *pressed {
                            self.keys.insert(*key);
                        } else {
                            self.keys.remove(key);
                        }
                        let direction = if *pressed {
                            Direction::Press
                        } else {
                            Direction::Release
                        };
                        let _ = self.enigo.key(target, direction);
                    }
                }
                InputEvent::ReleaseAll => self.release_all(),
            }
            self.applied += 1;
        }

        fn release_all(&mut self) {
            let keys: Vec<Key> = self.keys.drain().collect();
            for key in keys {
                if let Some(target) = key_to_enigo(key) {
                    let _ = self.enigo.key(target, Direction::Release);
                }
            }
            let buttons: Vec<MouseButton> = self.buttons.drain().collect();
            for button in buttons {
                self.button(button, false);
            }
        }

        fn applied(&self) -> u64 {
            self.applied
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[cfg(windows)]
    #[test]
    fn key_mapping_covers_common_keys() {
        assert!(key_to_enigo(Key::A).is_some());
        assert!(key_to_enigo(Key::F12).is_some());
        assert!(key_to_enigo(Key::ArrowUp).is_some());
        assert!(key_to_enigo(Key::ControlRight).is_some());
        assert!(key_to_enigo(Key::Pause).is_some());
    }
}
