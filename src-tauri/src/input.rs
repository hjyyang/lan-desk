use crate::protocol::{MonitorDescriptor, MouseBtn};
use std::collections::HashSet;

#[cfg(windows)]
mod win_impl {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
        KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
        MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
        MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };

/// 维护单个远控会话的键鼠按下状态，断开连接时自动释放所有未抬起按键，防止卡键
#[derive(Default)]
pub struct InputInjector {
    held_keys: HashSet<(u16, bool)>,
    held_mouse: HashSet<u8>,
}

impl InputInjector {
    pub fn new() -> Self {
        Self::default()
    }

    fn norm_to_virtual_desk(mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) -> (i32, i32) {
        let px = mon.left as f64 + x_norm.clamp(0.0, 1.0) * (mon.width.saturating_sub(1) as f64);
        let py = mon.top as f64 + y_norm.clamp(0.0, 1.0) * (mon.height.saturating_sub(1) as f64);

        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN) as f64;
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN) as f64;
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2) as f64;
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2) as f64;

            let dx = (((px - vx) * 65535.0) / (vw - 1.0)).round().clamp(0.0, 65535.0) as i32;
            let dy = (((py - vy) * 65535.0) / (vh - 1.0)).round().clamp(0.0, 65535.0) as i32;
            (dx, dy)
        }
    }

    fn send_mouse_raw(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: mouse_data,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn send_vk_raw(vk: u16, extended: bool, down: bool) {
        let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16 };
        let mut flags = KEYBD_EVENT_FLAGS(0);
        if extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        unsafe {
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    pub fn move_mouse(&mut self, mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) {
        let (dx, dy) = Self::norm_to_virtual_desk(mon, x_norm, y_norm);
        Self::send_mouse_raw(
            dx,
            dy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        );
    }

    pub fn mouse_button(
        &mut self,
        mon: &MonitorDescriptor,
        button: MouseBtn,
        down: bool,
        x_norm: f64,
        y_norm: f64,
    ) {
        let (dx, dy) = Self::norm_to_virtual_desk(mon, x_norm, y_norm);
        let (btn_id, btn_flag) = match (button, down) {
            (MouseBtn::Left, true) => (1u8, MOUSEEVENTF_LEFTDOWN),
            (MouseBtn::Left, false) => (1u8, MOUSEEVENTF_LEFTUP),
            (MouseBtn::Right, true) => (2u8, MOUSEEVENTF_RIGHTDOWN),
            (MouseBtn::Right, false) => (2u8, MOUSEEVENTF_RIGHTUP),
            (MouseBtn::Middle, true) => (3u8, MOUSEEVENTF_MIDDLEDOWN),
            (MouseBtn::Middle, false) => (3u8, MOUSEEVENTF_MIDDLEUP),
        };
        if down {
            self.held_mouse.insert(btn_id);
        } else {
            self.held_mouse.remove(&btn_id);
        }
        Self::send_mouse_raw(
            dx,
            dy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | btn_flag,
        );
    }

    pub fn mouse_wheel(&mut self, delta_x: i32, delta_y: i32) {
        if delta_y != 0 {
            Self::send_mouse_raw(0, 0, delta_y as u32, MOUSEEVENTF_WHEEL);
        }
        if delta_x != 0 {
            Self::send_mouse_raw(0, 0, delta_x as u32, MOUSEEVENTF_HWHEEL);
        }
    }

    pub fn key_event(&mut self, dom_code: &str, down: bool) {
        if let Some((vk, extended)) = dom_code_to_vk(dom_code) {
            if down {
                self.held_keys.insert((vk, extended));
            } else {
                self.held_keys.remove(&(vk, extended));
            }
            Self::send_vk_raw(vk, extended, down);
        }
    }

    pub fn special_combo(&mut self, combo: &str) {
        match combo {
            "win_d" => {
                // Win + D 显示桌面
                Self::send_vk_raw(0x5B, true, true);
                Self::send_vk_raw(0x44, false, true);
                Self::send_vk_raw(0x44, false, false);
                Self::send_vk_raw(0x5B, true, false);
            }
            "alt_tab" => {
                // Alt + Tab 切换窗口
                Self::send_vk_raw(0x12, false, true);
                Self::send_vk_raw(0x09, false, true);
                Self::send_vk_raw(0x09, false, false);
                Self::send_vk_raw(0x12, false, false);
            }
            "task_mgr" => {
                // Ctrl + Shift + Esc 打开任务管理器
                Self::send_vk_raw(0x11, false, true);
                Self::send_vk_raw(0x10, false, true);
                Self::send_vk_raw(0x1B, false, true);
                Self::send_vk_raw(0x1B, false, false);
                Self::send_vk_raw(0x10, false, false);
                Self::send_vk_raw(0x11, false, false);
            }
            "explorer" => {
                // Win + E 打开文件资源管理器
                Self::send_vk_raw(0x5B, true, true);
                Self::send_vk_raw(0x45, false, true);
                Self::send_vk_raw(0x45, false, false);
                Self::send_vk_raw(0x5B, true, false);
            }
            "lock" => {
                // Win + L 锁定屏幕
                Self::send_vk_raw(0x5B, true, true);
                Self::send_vk_raw(0x4C, false, true);
                Self::send_vk_raw(0x4C, false, false);
                Self::send_vk_raw(0x5B, true, false);
            }
            _ => {}
        }
    }

    pub fn release_all(&mut self) {
        for &(vk, ext) in &self.held_keys {
            Self::send_vk_raw(vk, ext, false);
        }
        self.held_keys.clear();

        for &btn in &self.held_mouse {
            let flag = match btn {
                1 => MOUSEEVENTF_LEFTUP,
                2 => MOUSEEVENTF_RIGHTUP,
                _ => MOUSEEVENTF_MIDDLEUP,
            };
            Self::send_mouse_raw(0, 0, 0, flag);
        }
        self.held_mouse.clear();
    }
}

impl Drop for InputInjector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn dom_code_to_vk(code: &str) -> Option<(u16, bool)> {
    // 字母键 KeyA..KeyZ
    if let Some(ch) = code.strip_prefix("Key") {
        if ch.len() == 1 {
            let b = ch.as_bytes()[0];
            if b.is_ascii_uppercase() {
                return Some((b as u16, false));
            }
        }
    }
    // 顶部数字键 Digit0..Digit9
    if let Some(d) = code.strip_prefix("Digit") {
        if d.len() == 1 {
            let b = d.as_bytes()[0];
            if b.is_ascii_digit() {
                return Some((b as u16, false));
            }
        }
    }
    // 功能键 F1..F12
    if let Some(f) = code.strip_prefix('F') {
        if let Ok(num) = f.parse::<u16>() {
            if (1..=12).contains(&num) {
                return Some((0x70 + (num - 1), false));
            }
        }
    }
    // 小键盘数字 Numpad0..Numpad9
    if let Some(n) = code.strip_prefix("Numpad") {
        if n.len() == 1 && n.as_bytes()[0].is_ascii_digit() {
            return Some((0x60 + (n.as_bytes()[0] - b'0') as u16, false));
        }
    }

    let mapped = match code {
        "Backspace" => (0x08, false),
        "Tab" => (0x09, false),
        "Enter" => (0x0D, false),
        "NumpadEnter" => (0x0D, true),
        "ShiftLeft" => (0xA0, false),
        "ShiftRight" => (0xA1, false),
        "ControlLeft" => (0xA2, false),
        "ControlRight" => (0xA3, true),
        "AltLeft" => (0xA4, false),
        "AltRight" => (0xA5, true),
        "Pause" => (0x13, false),
        "CapsLock" => (0x14, false),
        "Escape" => (0x1B, false),
        "Space" => (0x20, false),
        "PageUp" => (0x21, true),
        "PageDown" => (0x22, true),
        "End" => (0x23, true),
        "Home" => (0x24, true),
        "ArrowLeft" => (0x25, true),
        "ArrowUp" => (0x26, true),
        "ArrowRight" => (0x27, true),
        "ArrowDown" => (0x28, true),
        "PrintScreen" => (0x2C, true),
        "Insert" => (0x2D, true),
        "Delete" => (0x2E, true),
        "MetaLeft" | "OSLeft" => (0x5B, true),
        "MetaRight" | "OSRight" => (0x5C, true),
        "ContextMenu" => (0x5D, true),
        "NumpadMultiply" => (0x6A, false),
        "NumpadAdd" => (0x6B, false),
        "NumpadSubtract" => (0x6D, false),
        "NumpadDecimal" => (0x6E, false),
        "NumpadDivide" => (0x6F, true),
        "NumLock" => (0x90, true),
        "ScrollLock" => (0x91, false),
        "Semicolon" => (0xBA, false),
        "Equal" => (0xBB, false),
        "Comma" => (0xBC, false),
        "Minus" => (0xBD, false),
        "Period" => (0xBE, false),
        "Slash" => (0xBF, false),
        "Backquote" => (0xC0, false),
        "BracketLeft" => (0xDB, false),
        "Backslash" => (0xDC, false),
        "BracketRight" => (0xDD, false),
        "Quote" => (0xDE, false),
        _ => return None,
    };
    Some(mapped)
}
} // mod win_impl

#[cfg(windows)]
pub use win_impl::InputInjector;

#[cfg(not(windows))]
mod unix_impl {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use enigo::{Axis, Button, Coordinate, Mouse};
    use enigo::{
        Direction::{Click, Press, Release},
        Enigo, Key, Keyboard, Settings,
    };
    use std::process::Command;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    /// 整个进程生命周期内最多触发一次系统「辅助功能」授权弹窗，杜绝未授权期间高频鼠标包反复弹窗轰炸
    static PROMPTED_PERMISSION_ONCE: AtomicBool = AtomicBool::new(false);

    #[cfg(target_os = "macos")]
    mod mac_mouse {
        use crate::protocol::MouseBtn;
        use core_graphics::{
            display::CGPoint,
            event::{
                CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
                ScrollEventUnit,
            },
            event_source::{CGEventSource, CGEventSourceStateID},
        };
        use std::time::{Duration, Instant};

        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGEventSourceFlagsState(state_id: i32) -> u64;
        }

        /// macOS 原生 CoreGraphics 鼠标与拖拽注入器：
        /// 绕过 enigo 0.6.1 在 macOS 上反向计算增量 (`current_x - x`) 以及后台线程误调 `NSEvent::pressedMouseButtons()`
        /// 导致窗口一拖就飞出屏幕左侧或丢失 `LeftMouseDragged` 状态的严重缺陷。
        #[derive(Default)]
        pub struct MacMouseInjector {
            last_pos: Option<(f64, f64)>,
            held_buttons: [bool; 3], // 0: Left, 1: Right, 2: Middle
            last_click_btn: Option<MouseBtn>,
            last_click_time: Option<Instant>,
            last_click_pos: (f64, f64),
            click_count: i64,
            event_number: i64,
        }

        impl MacMouseInjector {
            fn event_source() -> Option<CGEventSource> {
                CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
                    .or_else(|_| CGEventSource::new(CGEventSourceStateID::HIDSystemState))
                    .ok()
            }

            fn current_cursor_pos() -> Option<(f64, f64)> {
                let src = Self::event_source()?;
                let ev = CGEvent::new(src).ok()?;
                let pt = ev.location();
                Some((pt.x, pt.y))
            }

            fn current_modifier_flags() -> CGEventFlags {
                // CombinedSessionState = 0，自动携带当前键盘按下的 Cmd / Shift / Option / Ctrl 修饰位
                let raw = unsafe { CGEventSourceFlagsState(0) };
                let mask = (CGEventFlags::CGEventFlagAlphaShift
                    | CGEventFlags::CGEventFlagShift
                    | CGEventFlags::CGEventFlagControl
                    | CGEventFlags::CGEventFlagAlternate
                    | CGEventFlags::CGEventFlagCommand)
                    .bits();
                CGEventFlags::from_bits_retain(raw & mask)
            }

            fn button_index(btn: MouseBtn) -> usize {
                match btn {
                    MouseBtn::Left => 0,
                    MouseBtn::Right => 1,
                    MouseBtn::Middle => 2,
                }
            }

            fn active_drag_target(&self) -> Option<(CGEventType, CGMouseButton, Option<i64>)> {
                if self.held_buttons[0] {
                    Some((CGEventType::LeftMouseDragged, CGMouseButton::Left, None))
                } else if self.held_buttons[1] {
                    Some((CGEventType::RightMouseDragged, CGMouseButton::Right, None))
                } else if self.held_buttons[2] {
                    Some((
                        CGEventType::OtherMouseDragged,
                        CGMouseButton::Center,
                        Some(2),
                    ))
                } else {
                    None
                }
            }

            fn emit_move_or_drag(&mut self, xf: f64, yf: f64) {
                let (prev_x, prev_y) = self
                    .last_pos
                    .or_else(Self::current_cursor_pos)
                    .unwrap_or((xf, yf));
                let dx = (xf - prev_x).round() as i64;
                let dy = (yf - prev_y).round() as i64;
                self.last_pos = Some((xf, yf));

                // 移动超过 6pt 立即打断多击计数，防止拖拽窗口标题栏后再次点击误触发双击最大化
                if (xf - self.last_click_pos.0).hypot(yf - self.last_click_pos.1) > 6.0 {
                    self.click_count = 0;
                }

                let Some(src) = Self::event_source() else {
                    return;
                };

                let (event_type, cg_btn, btn_num, is_drag) =
                    if let Some((et, cb, bn)) = self.active_drag_target() {
                        (et, cb, bn, true)
                    } else {
                        (CGEventType::MouseMoved, CGMouseButton::Left, None, false)
                    };

                let Ok(event) =
                    CGEvent::new_mouse_event(src, event_type, CGPoint::new(xf, yf), cg_btn)
                else {
                    return;
                };

                event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx);
                event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy);
                if is_drag {
                    event.set_integer_value_field(
                        EventField::MOUSE_EVENT_NUMBER,
                        self.event_number.max(1),
                    );
                    event.set_integer_value_field(
                        EventField::MOUSE_EVENT_CLICK_STATE,
                        self.click_count.max(1),
                    );
                    event.set_double_value_field(EventField::MOUSE_EVENT_PRESSURE, 1.0);
                }
                if let Some(n) = btn_num {
                    event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, n);
                }
                event.set_flags(Self::current_modifier_flags());
                event.post(CGEventTapLocation::HID);
            }

            pub fn move_to(&mut self, xf: f64, yf: f64) {
                self.emit_move_or_drag(xf, yf);
            }

            pub fn button(&mut self, button: MouseBtn, down: bool, xf: f64, yf: f64) {
                let idx = Self::button_index(button);
                let (prev_x, prev_y) = self
                    .last_pos
                    .or_else(Self::current_cursor_pos)
                    .unwrap_or((xf, yf));
                let dx = (xf - prev_x).round() as i64;
                let dy = (yf - prev_y).round() as i64;

                if down {
                    // 按下前若光标坐标有变化，先同步一次移动事件再按下，确保落点精准
                    if !self.held_buttons.iter().any(|&h| h) && (dx != 0 || dy != 0) {
                        self.emit_move_or_drag(xf, yf);
                    }
                    self.held_buttons[idx] = true;
                    self.event_number = self.event_number.wrapping_add(1).max(1);

                    let is_multi = self.last_click_btn == Some(button)
                        && self
                            .last_click_time
                            .map(|t| t.elapsed() < Duration::from_millis(480))
                            .unwrap_or(false)
                        && (xf - self.last_click_pos.0).hypot(yf - self.last_click_pos.1) <= 6.0
                        && self.click_count >= 1;

                    self.click_count = if is_multi {
                        if self.click_count >= 3 {
                            1
                        } else {
                            self.click_count + 1
                        }
                    } else {
                        1
                    };
                    self.last_click_btn = Some(button);
                    self.last_click_time = Some(Instant::now());
                    self.last_click_pos = (xf, yf);
                    self.last_pos = Some((xf, yf));
                } else {
                    // 松开前若仍在拖拽且末尾有位移，先补发最后一帧 Dragged 确保窗口/文件停在松手终点
                    if self.held_buttons[idx] && (dx != 0 || dy != 0) {
                        self.emit_move_or_drag(xf, yf);
                    }
                    self.held_buttons[idx] = false;
                    self.last_pos = Some((xf, yf));
                }

                let Some(src) = Self::event_source() else {
                    return;
                };

                let (event_type, cg_btn, btn_num) = match (button, down) {
                    (MouseBtn::Left, true) => (CGEventType::LeftMouseDown, CGMouseButton::Left, None),
                    (MouseBtn::Left, false) => (CGEventType::LeftMouseUp, CGMouseButton::Left, None),
                    (MouseBtn::Right, true) => {
                        (CGEventType::RightMouseDown, CGMouseButton::Right, None)
                    }
                    (MouseBtn::Right, false) => {
                        (CGEventType::RightMouseUp, CGMouseButton::Right, None)
                    }
                    (MouseBtn::Middle, true) => (
                        CGEventType::OtherMouseDown,
                        CGMouseButton::Center,
                        Some(2i64),
                    ),
                    (MouseBtn::Middle, false) => {
                        (CGEventType::OtherMouseUp, CGMouseButton::Center, Some(2i64))
                    }
                };

                let Ok(event) =
                    CGEvent::new_mouse_event(src, event_type, CGPoint::new(xf, yf), cg_btn)
                else {
                    return;
                };

                event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, 0);
                event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, 0);
                event.set_integer_value_field(
                    EventField::MOUSE_EVENT_CLICK_STATE,
                    self.click_count.max(1),
                );
                event.set_integer_value_field(
                    EventField::MOUSE_EVENT_NUMBER,
                    self.event_number.max(1),
                );
                event.set_double_value_field(
                    EventField::MOUSE_EVENT_PRESSURE,
                    if down { 1.0 } else { 0.0 },
                );
                if let Some(n) = btn_num {
                    event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, n);
                }
                event.set_flags(Self::current_modifier_flags());
                event.post(CGEventTapLocation::HID);
            }

            pub fn scroll(&mut self, delta_x: i32, delta_y: i32) {
                let Some(src) = Self::event_source() else {
                    return;
                };
                // 协议中 delta_y > 0 为向上滚，delta_y < 0 为向下滚；CoreGraphics wheel1 正数为向上滚
                let wheel1 = if delta_y == 0 {
                    0
                } else {
                    let s = delta_y / 120;
                    if s != 0 {
                        s.clamp(-10, 10)
                    } else {
                        delta_y.signum()
                    }
                };
                let wheel2 = if delta_x == 0 {
                    0
                } else {
                    let s = -delta_x / 120;
                    if s != 0 {
                        s.clamp(-10, 10)
                    } else {
                        -delta_x.signum()
                    }
                };
                if wheel1 == 0 && wheel2 == 0 {
                    return;
                }
                let wheel_count = if wheel2 != 0 { 2 } else { 1 };
                if let Ok(event) = CGEvent::new_scroll_event(
                    src,
                    ScrollEventUnit::LINE,
                    wheel_count,
                    wheel1,
                    wheel2,
                    0,
                ) {
                    event.set_flags(Self::current_modifier_flags());
                    event.post(CGEventTapLocation::HID);
                }
            }

            pub fn release_all(&mut self) {
                let (xf, yf) = self
                    .last_pos
                    .or_else(Self::current_cursor_pos)
                    .unwrap_or((0.0, 0.0));
                if self.held_buttons[0] {
                    self.button(MouseBtn::Left, false, xf, yf);
                }
                if self.held_buttons[1] {
                    self.button(MouseBtn::Right, false, xf, yf);
                }
                if self.held_buttons[2] {
                    self.button(MouseBtn::Middle, false, xf, yf);
                }
            }
        }
    }

    /// macOS (原生 CGEvent 鼠标 + Enigo 键盘) 与 Linux (X11 XTest / Wayland Virtual Input) 跨平台键鼠注入器
    #[derive(Default)]
    pub struct InputInjector {
        enigo: Option<Enigo>,
        last_enigo_retry: Option<Instant>,
        held_keys: HashSet<Key>,
        #[cfg(not(target_os = "macos"))]
        held_mouse: HashSet<Button>,
        #[cfg(target_os = "macos")]
        mac_mouse: mac_mouse::MacMouseInjector,
    }

    impl InputInjector {
        pub fn new() -> Self {
            let should_prompt = !PROMPTED_PERMISSION_ONCE.swap(true, Ordering::SeqCst);
            let settings = Settings {
                open_prompt_to_get_permissions: should_prompt,
                ..Settings::default()
            };
            Self {
                enigo: Enigo::new(&settings).ok(),
                last_enigo_retry: Some(Instant::now()),
                held_keys: HashSet::new(),
                #[cfg(not(target_os = "macos"))]
                held_mouse: HashSet::new(),
                #[cfg(target_os = "macos")]
                mac_mouse: mac_mouse::MacMouseInjector::default(),
            }
        }

        /// 懒加载节流重试连接：
        /// - 绝不在每次鼠标移动时重复触发 macOS 系统授权弹窗；
        /// - 用户在「系统设置 → 辅助功能」中开启权限后 1.5s 内即可无感热生效，无需重启应用。
        fn ensure_enigo(&mut self) -> Option<&mut Enigo> {
            if self.enigo.is_none() {
                let can_retry = self
                    .last_enigo_retry
                    .map(|t| t.elapsed() >= Duration::from_millis(1500))
                    .unwrap_or(true);
                if can_retry {
                    self.last_enigo_retry = Some(Instant::now());
                    let should_prompt = !PROMPTED_PERMISSION_ONCE.swap(true, Ordering::SeqCst);
                    let settings = Settings {
                        open_prompt_to_get_permissions: should_prompt,
                        ..Settings::default()
                    };
                    self.enigo = Enigo::new(&settings).ok();
                }
            }
            self.enigo.as_mut()
        }

        #[cfg(target_os = "macos")]
        fn norm_to_screen_point_f64(mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) -> (f64, f64) {
            let px = mon.left as f64
                + x_norm.clamp(0.0, 1.0) * (mon.width.saturating_sub(1) as f64);
            let py = mon.top as f64
                + y_norm.clamp(0.0, 1.0) * (mon.height.saturating_sub(1) as f64);
            (px, py)
        }

        #[cfg(not(target_os = "macos"))]
        fn norm_to_screen_point(mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) -> (i32, i32) {
            let px = mon.left as f64
                + x_norm.clamp(0.0, 1.0) * (mon.width.saturating_sub(1) as f64);
            let py = mon.top as f64
                + y_norm.clamp(0.0, 1.0) * (mon.height.saturating_sub(1) as f64);
            (px.round() as i32, py.round() as i32)
        }

        pub fn move_mouse(&mut self, mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) {
            #[cfg(target_os = "macos")]
            {
                let _ = self.ensure_enigo();
                let (xf, yf) = Self::norm_to_screen_point_f64(mon, x_norm, y_norm);
                self.mac_mouse.move_to(xf, yf);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let (x, y) = Self::norm_to_screen_point(mon, x_norm, y_norm);
                if let Some(e) = self.ensure_enigo() {
                    let _ = e.move_mouse(x, y, Coordinate::Abs);
                }
            }
        }

        pub fn mouse_button(
            &mut self,
            mon: &MonitorDescriptor,
            button: MouseBtn,
            down: bool,
            x_norm: f64,
            y_norm: f64,
        ) {
            #[cfg(target_os = "macos")]
            {
                let _ = self.ensure_enigo();
                let (xf, yf) = Self::norm_to_screen_point_f64(mon, x_norm, y_norm);
                self.mac_mouse.button(button, down, xf, yf);
            }
            #[cfg(not(target_os = "macos"))]
            {
                let (x, y) = Self::norm_to_screen_point(mon, x_norm, y_norm);
                let btn = match button {
                    MouseBtn::Left => Button::Left,
                    MouseBtn::Right => Button::Right,
                    MouseBtn::Middle => Button::Middle,
                };
                if down {
                    self.held_mouse.insert(btn);
                } else {
                    self.held_mouse.remove(&btn);
                }
                let dir = if down { Press } else { Release };
                if let Some(e) = self.ensure_enigo() {
                    let _ = e.move_mouse(x, y, Coordinate::Abs);
                    let _ = e.button(btn, dir);
                }
            }
        }

        pub fn mouse_wheel(&mut self, delta_x: i32, delta_y: i32) {
            #[cfg(target_os = "macos")]
            {
                let _ = self.ensure_enigo();
                self.mac_mouse.scroll(delta_x, delta_y);
            }
            #[cfg(not(target_os = "macos"))]
            {
                // 协议中 delta_y: 向上滚为 +120，向下滚为 -120；enigo 中 Vertical 正数为向下滚，负数为向上滚
                if let Some(e) = self.ensure_enigo() {
                    if delta_y != 0 {
                        let raw_steps = -delta_y / 120;
                        let steps = if raw_steps != 0 {
                            raw_steps.clamp(-10, 10)
                        } else {
                            -delta_y.signum()
                        };
                        let _ = e.scroll(steps, Axis::Vertical);
                    }
                    if delta_x != 0 {
                        let raw_steps = delta_x / 120;
                        let steps = if raw_steps != 0 {
                            raw_steps.clamp(-10, 10)
                        } else {
                            delta_x.signum()
                        };
                        let _ = e.scroll(steps, Axis::Horizontal);
                    }
                }
            }
        }

        pub fn key_event(&mut self, dom_code: &str, down: bool) {
            let Some(key) = dom_code_to_enigo_key(dom_code) else {
                return;
            };
            if down {
                self.held_keys.insert(key);
            } else {
                self.held_keys.remove(&key);
            }
            let dir = if down { Press } else { Release };
            if let Some(e) = self.ensure_enigo() {
                let _ = e.key(key, dir);
            }
        }

        pub fn special_combo(&mut self, combo: &str) {
            match combo {
                "win_d" => {
                    // 显示桌面：macOS 为 F11，Linux 为 Super + D
                    if let Some(e) = self.ensure_enigo() {
                        #[cfg(target_os = "macos")]
                        {
                            let _ = e.key(Key::F11, Click);
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = e.key(Key::Meta, Press);
                            let _ = e.key(Key::Unicode('d'), Click);
                            let _ = e.key(Key::Meta, Release);
                        }
                    }
                }
                "alt_tab" => {
                    // 切换窗口：macOS 为 Cmd + Tab，Linux 为 Alt + Tab
                    if let Some(e) = self.ensure_enigo() {
                        #[cfg(target_os = "macos")]
                        let modifier = Key::Meta;
                        #[cfg(not(target_os = "macos"))]
                        let modifier = Key::Alt;

                        let _ = e.key(modifier, Press);
                        let _ = e.key(Key::Tab, Click);
                        let _ = e.key(modifier, Release);
                    }
                }
                "task_mgr" => {
                    // 任务管理 / 强制退出：macOS 为 Cmd+Option+Esc，Linux 为 Ctrl+Shift+Esc
                    if let Some(e) = self.ensure_enigo() {
                        #[cfg(target_os = "macos")]
                        {
                            let _ = e.key(Key::Meta, Press);
                            let _ = e.key(Key::Alt, Press);
                            let _ = e.key(Key::Escape, Click);
                            let _ = e.key(Key::Alt, Release);
                            let _ = e.key(Key::Meta, Release);
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = e.key(Key::Control, Press);
                            let _ = e.key(Key::Shift, Press);
                            let _ = e.key(Key::Escape, Click);
                            let _ = e.key(Key::Shift, Release);
                            let _ = e.key(Key::Control, Release);
                        }
                    }
                }
                "explorer" => {
                    // 打开主目录文件管理器 (macOS Finder / Linux Files)
                    let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
                    #[cfg(target_os = "macos")]
                    let _ = Command::new("open").arg(&home).spawn();
                    #[cfg(not(target_os = "macos"))]
                    let _ = Command::new("xdg-open").arg(&home).spawn();
                }
                "lock" => {
                    // 锁定屏幕：macOS 为 Ctrl + Cmd + Q，Linux 为 Super + L
                    if let Some(e) = self.ensure_enigo() {
                        #[cfg(target_os = "macos")]
                        {
                            let _ = e.key(Key::Control, Press);
                            let _ = e.key(Key::Meta, Press);
                            let _ = e.key(Key::Unicode('q'), Click);
                            let _ = e.key(Key::Meta, Release);
                            let _ = e.key(Key::Control, Release);
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = e.key(Key::Meta, Press);
                            let _ = e.key(Key::Unicode('l'), Click);
                            let _ = e.key(Key::Meta, Release);
                        }
                    }
                }
                _ => {}
            }
        }

        pub fn release_all(&mut self) {
            let keys: Vec<Key> = self.held_keys.drain().collect();
            if let Some(e) = self.enigo.as_mut() {
                for k in keys {
                    let _ = e.key(k, Release);
                }
            }
            #[cfg(target_os = "macos")]
            {
                self.mac_mouse.release_all();
            }
            #[cfg(not(target_os = "macos"))]
            {
                let btns: Vec<Button> = self.held_mouse.drain().collect();
                if let Some(e) = self.enigo.as_mut() {
                    for b in btns {
                        let _ = e.button(b, Release);
                    }
                }
            }
        }
    }

    impl Drop for InputInjector {
        fn drop(&mut self) {
            self.release_all();
        }
    }

    fn dom_code_to_enigo_key(code: &str) -> Option<Key> {
        if let Some(ch) = code.strip_prefix("Key") {
            if ch.len() == 1 {
                let b = ch.as_bytes()[0];
                if b.is_ascii_uppercase() {
                    return Some(Key::Unicode((b as char).to_ascii_lowercase()));
                }
            }
        }
        if let Some(d) = code.strip_prefix("Digit") {
            if d.len() == 1 {
                let b = d.as_bytes()[0];
                if b.is_ascii_digit() {
                    return Some(Key::Unicode(b as char));
                }
            }
        }
        if let Some(n) = code.strip_prefix("Numpad") {
            let numpad_key = match n {
                "0" => Some(Key::Numpad0),
                "1" => Some(Key::Numpad1),
                "2" => Some(Key::Numpad2),
                "3" => Some(Key::Numpad3),
                "4" => Some(Key::Numpad4),
                "5" => Some(Key::Numpad5),
                "6" => Some(Key::Numpad6),
                "7" => Some(Key::Numpad7),
                "8" => Some(Key::Numpad8),
                "9" => Some(Key::Numpad9),
                _ => None,
            };
            if numpad_key.is_some() {
                return numpad_key;
            }
        }

        let mapped = match code {
            "F1" => Key::F1,
            "F2" => Key::F2,
            "F3" => Key::F3,
            "F4" => Key::F4,
            "F5" => Key::F5,
            "F6" => Key::F6,
            "F7" => Key::F7,
            "F8" => Key::F8,
            "F9" => Key::F9,
            "F10" => Key::F10,
            "F11" => Key::F11,
            "F12" => Key::F12,
            "Backspace" => Key::Backspace,
            "Tab" => Key::Tab,
            "Enter" | "NumpadEnter" => Key::Return,
            "ShiftLeft" => Key::LShift,
            "ShiftRight" => Key::RShift,
            "ControlLeft" => Key::LControl,
            "ControlRight" => Key::RControl,
            "AltLeft" => Key::Alt,
            #[cfg(target_os = "macos")]
            "AltRight" => Key::ROption,
            #[cfg(not(target_os = "macos"))]
            "AltRight" => Key::Alt,
            "CapsLock" => Key::CapsLock,
            "Escape" => Key::Escape,
            "Space" => Key::Space,
            "PageUp" => Key::PageUp,
            "PageDown" => Key::PageDown,
            "End" => Key::End,
            "Home" => Key::Home,
            "ArrowLeft" => Key::LeftArrow,
            "ArrowUp" => Key::UpArrow,
            "ArrowRight" => Key::RightArrow,
            "ArrowDown" => Key::DownArrow,
            "Delete" => Key::Delete,
            #[cfg(not(target_os = "macos"))]
            "Insert" => Key::Insert,
            #[cfg(target_os = "macos")]
            "Insert" => Key::Help,
            #[cfg(not(target_os = "macos"))]
            "PrintScreen" => Key::PrintScr,
            #[cfg(target_os = "macos")]
            "PrintScreen" => Key::F13,
            #[cfg(not(target_os = "macos"))]
            "Pause" => Key::Pause,
            #[cfg(target_os = "macos")]
            "Pause" => Key::F15,
            #[cfg(not(target_os = "macos"))]
            "NumLock" => Key::Numlock,
            #[cfg(all(unix, not(target_os = "macos")))]
            "ScrollLock" => Key::ScrollLock,
            "MetaLeft" | "OSLeft" => Key::Meta,
            #[cfg(target_os = "macos")]
            "MetaRight" | "OSRight" => Key::RCommand,
            #[cfg(not(target_os = "macos"))]
            "MetaRight" | "OSRight" => Key::Meta,
            "NumpadMultiply" => Key::Multiply,
            "NumpadAdd" => Key::Add,
            "NumpadSubtract" => Key::Subtract,
            "NumpadDecimal" => Key::Decimal,
            "NumpadDivide" => Key::Divide,
            "Semicolon" => Key::Unicode(';'),
            "Equal" => Key::Unicode('='),
            "Comma" => Key::Unicode(','),
            "Minus" => Key::Unicode('-'),
            "Period" => Key::Unicode('.'),
            "Slash" => Key::Unicode('/'),
            "Backquote" => Key::Unicode('`'),
            "BracketLeft" => Key::Unicode('['),
            "Backslash" => Key::Unicode('\\'),
            "BracketRight" => Key::Unicode(']'),
            "Quote" => Key::Unicode('\''),
            _ => return None,
        };
        Some(mapped)
    }
}

#[cfg(not(windows))]
pub use unix_impl::InputInjector;
