use crate::protocol::{MonitorDescriptor, MouseBtn};
use std::collections::HashSet;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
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

    pub fn move_mouse(&self, mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) {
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

    pub fn mouse_wheel(&self, delta_x: i32, delta_y: i32) {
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
