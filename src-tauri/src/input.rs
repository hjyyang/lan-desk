use crate::protocol::{MonitorDescriptor, MouseBtn};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InjectOutcome {
    #[default]
    Ok,
    BlockedByUipi,
    BlockedBySecureDesktop,
}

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
    last_outcome: InjectOutcome,
}

impl InputInjector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_outcome(&self) -> InjectOutcome {
        self.last_outcome
    }

    fn record_send_result(&mut self, sent: u32) {
        if sent > 0 {
            self.last_outcome = InjectOutcome::Ok;
        } else if matches!(
            crate::win_privilege::is_input_desktop_accessible(),
            Some(false)
        ) {
            self.last_outcome = InjectOutcome::BlockedBySecureDesktop;
        } else if !crate::win_privilege::is_running_as_admin() {
            self.last_outcome = InjectOutcome::BlockedByUipi;
        } else {
            self.last_outcome = InjectOutcome::BlockedBySecureDesktop;
        }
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

    fn send_mouse_raw(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> u32 {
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
        unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) }
    }

    fn send_vk_raw(vk: u16, extended: bool, down: bool) -> u32 {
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
        unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) }
    }

    pub fn move_mouse(&mut self, mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) {
        let (dx, dy) = Self::norm_to_virtual_desk(mon, x_norm, y_norm);
        let sent = Self::send_mouse_raw(
            dx,
            dy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
        );
        self.record_send_result(sent);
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
        let sent = Self::send_mouse_raw(
            dx,
            dy,
            0,
            MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | btn_flag,
        );
        if sent > 0 {
            if down {
                self.held_mouse.insert(btn_id);
            } else {
                self.held_mouse.remove(&btn_id);
            }
        }
        self.record_send_result(sent);
    }

    pub fn mouse_wheel(&mut self, delta_x: i32, delta_y: i32) {
        if delta_y != 0 {
            let sent = Self::send_mouse_raw(0, 0, delta_y as u32, MOUSEEVENTF_WHEEL);
            self.record_send_result(sent);
        }
        if delta_x != 0 {
            let sent = Self::send_mouse_raw(0, 0, delta_x as u32, MOUSEEVENTF_HWHEEL);
            self.record_send_result(sent);
        }
    }

    pub fn key_event(&mut self, dom_code: &str, down: bool) {
        if let Some((vk, extended)) = dom_code_to_vk(dom_code) {
            let sent = Self::send_vk_raw(vk, extended, down);
            if sent > 0 {
                if down {
                    self.held_keys.insert((vk, extended));
                } else {
                    self.held_keys.remove(&(vk, extended));
                }
            }
            self.record_send_result(sent);
        }
    }

    pub fn special_combo(&mut self, combo: &str) {
        match combo {
            "win_d" => {
                // Win + D 显示桌面
                let s = Self::send_vk_raw(0x5B, true, true);
                let _ = Self::send_vk_raw(0x44, false, true);
                let _ = Self::send_vk_raw(0x44, false, false);
                let _ = Self::send_vk_raw(0x5B, true, false);
                self.record_send_result(s);
            }
            "alt_tab" => {
                // Alt + Tab 切换窗口
                let s = Self::send_vk_raw(0x12, false, true);
                let _ = Self::send_vk_raw(0x09, false, true);
                let _ = Self::send_vk_raw(0x09, false, false);
                let _ = Self::send_vk_raw(0x12, false, false);
                self.record_send_result(s);
            }
            "task_mgr" => {
                // Ctrl + Shift + Esc 打开任务管理器
                let s = Self::send_vk_raw(0x11, false, true);
                let _ = Self::send_vk_raw(0x10, false, true);
                let _ = Self::send_vk_raw(0x1B, false, true);
                let _ = Self::send_vk_raw(0x1B, false, false);
                let _ = Self::send_vk_raw(0x10, false, false);
                let _ = Self::send_vk_raw(0x11, false, false);
                self.record_send_result(s);
            }
            "explorer" => {
                // Win + E 打开文件资源管理器
                let s = Self::send_vk_raw(0x5B, true, true);
                let _ = Self::send_vk_raw(0x45, false, true);
                let _ = Self::send_vk_raw(0x45, false, false);
                let _ = Self::send_vk_raw(0x5B, true, false);
                self.record_send_result(s);
            }
            "lock" => {
                // Win + L 锁定屏幕
                let s = Self::send_vk_raw(0x5B, true, true);
                let _ = Self::send_vk_raw(0x4C, false, true);
                let _ = Self::send_vk_raw(0x4C, false, false);
                let _ = Self::send_vk_raw(0x5B, true, false);
                self.record_send_result(s);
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

    #[cfg(target_os = "linux")]
    mod linux_wayland_portal {
        use crate::protocol::{MonitorDescriptor, MouseBtn};
        use ashpd::desktop::{
            remote_desktop::{
                Axis as PortalAxis, DeviceType, KeyState, RemoteDesktop, SelectDevicesOptions,
            },
            screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
            PersistMode, Session,
        };
        use std::fs;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::{Arc, Mutex, OnceLock};
        use std::time::Duration;
        use tokio::sync::{mpsc, Notify};

        // Linux input-event-codes.h 标准鼠标按键码
        pub const BTN_LEFT: i32 = 0x110;
        pub const BTN_RIGHT: i32 = 0x111;
        pub const BTN_MIDDLE: i32 = 0x112;

        #[derive(Clone, Debug)]
        struct PortalStreamInfo {
            node_id: u32,
            pos: Option<(i32, i32)>,
            size: Option<(i32, i32)>,
        }

        #[derive(Clone, Copy, Debug)]
        struct MoveTarget {
            mon_index: usize,
            mon_left: i32,
            mon_top: i32,
            mon_width: u32,
            mon_height: u32,
            x_norm: f64,
            y_norm: f64,
        }

        enum PortalCmd {
            Button {
                target: Option<MoveTarget>,
                evdev_btn: i32,
                pressed: bool,
            },
            Scroll {
                horizontal: bool,
                steps: i32,
            },
            Key {
                evdev_code: i32,
                pressed: bool,
            },
        }

        pub struct WaylandPortalClient {
            ready: Arc<AtomicBool>,
            desired_epoch: Arc<AtomicU64>,
            latest_move: Arc<Mutex<Option<MoveTarget>>>,
            wake_notify: Arc<Notify>,
            cmd_tx: mpsc::UnboundedSender<PortalCmd>,
        }

        pub fn is_wayland_session() -> bool {
            let xdg = std::env::var_os("XDG_SESSION_TYPE")
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let wl = std::env::var_os("WAYLAND_DISPLAY")
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            xdg == "wayland" || wl.contains("wayland")
        }

        fn token_file_path() -> PathBuf {
            let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
            let dir = base.join("LANDesk");
            let _ = fs::create_dir_all(&dir);
            dir.join("wayland_portal_token")
        }

        fn load_saved_token() -> Option<String> {
            fs::read_to_string(token_file_path())
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        }

        fn save_token(token: &str) {
            if !token.trim().is_empty() {
                let _ = fs::write(token_file_path(), token.trim());
            }
        }

        fn clear_saved_token() {
            let _ = fs::remove_file(token_file_path());
        }

        async fn open_portal_session_once(
            restore_token: Option<&str>,
        ) -> Result<(RemoteDesktop, Session<RemoteDesktop>, Vec<PortalStreamInfo>), String>
        {
            let proxy = RemoteDesktop::new()
                .await
                .map_err(|e| format!("连接 RemoteDesktop Portal 失败: {e}"))?;
            let session = proxy
                .create_session(Default::default())
                .await
                .map_err(|e| format!("创建 RemoteDesktop 会话失败: {e}"))?;

            let mut dev_opts = SelectDevicesOptions::default()
                .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
                .set_persist_mode(PersistMode::ExplicitlyRevoked);
            if let Some(tok) = restore_token {
                dev_opts = dev_opts.set_restore_token(tok);
            }
            proxy
                .select_devices(&session, dev_opts)
                .await
                .map_err(|e| format!("请求键鼠控制权限失败: {e}"))?;

            // 联合挂载 ScreenCast 流元数据以获取各显示器逻辑坐标系与 PipeWire node_id，供 NotifyPointerMotionAbsolute 绝对定位使用
            if let Ok(sc) = Screencast::new().await {
                let sc_opts = SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::HIDDEN)
                    .set_sources(SourceType::MONITOR)
                    .set_multiple(true)
                    .set_persist_mode(PersistMode::ExplicitlyRevoked);
                let _ = sc.select_sources(&session, sc_opts).await;
            }

            let selected = proxy
                .start(&session, None, Default::default())
                .await
                .map_err(|e| format!("启动 Wayland 远控授权失败: {e}"))?
                .response()
                .map_err(|e| format!("用户拒绝或取消了 Wayland 远控授权: {e}"))?;

            if !selected.devices().contains(DeviceType::POINTER) || selected.streams().is_empty() {
                let _ = session.close().await;
                return Err(
                    "Wayland 远控会话未同时授予屏幕与鼠标控制权限（请在弹窗中勾选显示器并开启允许远程交互）"
                        .to_string(),
                );
            }

            if let Some(tok) = selected.restore_token() {
                save_token(tok);
            }

            let mut streams: Vec<PortalStreamInfo> = selected
                .streams()
                .iter()
                .map(|s| PortalStreamInfo {
                    node_id: s.pipe_wire_node_id(),
                    pos: s.position(),
                    size: s.size(),
                })
                .collect();

            streams.sort_by_key(|s| {
                let (x, y) = s.pos.unwrap_or((0, 0));
                (x, y)
            });

            Ok((proxy, session, streams))
        }

        async fn open_portal_session_with_fallback(
        ) -> Result<(RemoteDesktop, Session<RemoteDesktop>, Vec<PortalStreamInfo>), String>
        {
            if let Some(tok) = load_saved_token() {
                match open_portal_session_once(Some(&tok)).await {
                    Ok(ok) => return Ok(ok),
                    Err(_) => {
                        clear_saved_token();
                    }
                }
            }
            open_portal_session_once(None).await
        }

        fn map_move_coords(
            streams: &[PortalStreamInfo],
            t: &MoveTarget,
        ) -> Option<(u32, f64, f64)> {
            let stream = if streams.len() == 1 {
                streams.first()?
            } else {
                streams
                    .iter()
                    .find(|s| s.pos == Some((t.mon_left, t.mon_top)))
                    .or_else(|| streams.get(t.mon_index))
                    .or_else(|| streams.first())?
            };

            let (sw, sh) = stream
                .size
                .filter(|&(w, h)| w > 1 && h > 1)
                .unwrap_or((t.mon_width.max(2) as i32, t.mon_height.max(2) as i32));

            let x = t.x_norm.clamp(0.0, 1.0) * ((sw - 1).max(1) as f64);
            let y = t.y_norm.clamp(0.0, 1.0) * ((sh - 1).max(1) as f64);
            Some((stream.node_id, x, y))
        }

        async fn flush_move(
            proxy: &RemoteDesktop,
            session: &Session<RemoteDesktop>,
            streams: &[PortalStreamInfo],
            t: MoveTarget,
        ) -> Result<(), ashpd::Error> {
            if let Some((node_id, x, y)) = map_move_coords(streams, &t) {
                proxy
                    .notify_pointer_motion_absolute(session, node_id, x, y, Default::default())
                    .await?;
            }
            Ok(())
        }

        pub fn global_portal() -> Option<&'static WaylandPortalClient> {
            if !is_wayland_session() {
                return None;
            }
            static PORTAL: OnceLock<WaylandPortalClient> = OnceLock::new();
            Some(PORTAL.get_or_init(|| {
                let ready = Arc::new(AtomicBool::new(false));
                let desired_epoch = Arc::new(AtomicU64::new(1));
                let latest_move: Arc<Mutex<Option<MoveTarget>>> = Arc::new(Mutex::new(None));
                let wake_notify = Arc::new(Notify::new());
                let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<PortalCmd>();

                let ready_bg = ready.clone();
                let epoch_bg = desired_epoch.clone();
                let move_bg = latest_move.clone();
                let notify_bg = wake_notify.clone();

                std::thread::spawn(move || {
                    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    else {
                        return;
                    };

                    rt.block_on(async move {
                        let mut handled_epoch = 0u64;
                        loop {
                            let target_epoch = epoch_bg.load(Ordering::SeqCst);
                            if target_epoch == handled_epoch {
                                notify_bg.notified().await;
                                continue;
                            }
                            handled_epoch = target_epoch;

                            // 丢弃授权完成前积压的旧按键指令，避免授权通过瞬间误点
                            while cmd_rx.try_recv().is_ok() {}
                            *move_bg.lock().unwrap() = None;

                            let (proxy, session, streams) =
                                match open_portal_session_with_fallback().await {
                                    Ok(ok) => ok,
                                    Err(e) => {
                                        eprintln!("[Wayland Portal] 未启用全局远控会话: {e}");
                                        tokio::time::sleep(Duration::from_secs(3)).await;
                                        continue;
                                    }
                                };

                            ready_bg.store(true, Ordering::SeqCst);

                            // 事件注入循环：优先保序执行点击/按键/滚轮，高频鼠标移动自动合并取最新坐标零积压发送
                            loop {
                                let mut session_broken = false;
                                tokio::select! {
                                    biased;
                                    maybe_cmd = cmd_rx.recv() => {
                                        let Some(cmd) = maybe_cmd else {
                                            return;
                                        };
                                        let _ = move_bg.lock().unwrap().take();
                                        let res = match cmd {
                                            PortalCmd::Button { target, evdev_btn, pressed } => {
                                                if let Some(t) = target {
                                                    let _ = flush_move(&proxy, &session, &streams, t).await;
                                                }
                                                let st = if pressed { KeyState::Pressed } else { KeyState::Released };
                                                proxy.notify_pointer_button(&session, evdev_btn, st, Default::default()).await
                                            }
                                            PortalCmd::Scroll { horizontal, steps } => {
                                                let axis = if horizontal { PortalAxis::Horizontal } else { PortalAxis::Vertical };
                                                proxy.notify_pointer_axis_discrete(&session, axis, steps, Default::default()).await
                                            }
                                            PortalCmd::Key { evdev_code, pressed } => {
                                                let st = if pressed { KeyState::Pressed } else { KeyState::Released };
                                                proxy.notify_keyboard_keycode(&session, evdev_code, st, Default::default()).await
                                            }
                                        };
                                        if res.is_err() {
                                            session_broken = true;
                                        }
                                    }
                                    _ = notify_bg.notified() => {
                                        let pending = move_bg.lock().unwrap().take();
                                        if let Some(target) = pending {
                                            if flush_move(&proxy, &session, &streams, target).await.is_err() {
                                                session_broken = true;
                                            }
                                        }
                                    }
                                }

                                if session_broken {
                                    ready_bg.store(false, Ordering::SeqCst);
                                    let _ = session.close().await;
                                    tokio::time::sleep(Duration::from_secs(2)).await;
                                    break;
                                }
                            }
                        }
                    });
                });

                WaylandPortalClient {
                    ready,
                    desired_epoch,
                    latest_move,
                    wake_notify,
                    cmd_tx,
                }
            }))
        }

        impl WaylandPortalClient {
            pub fn request_activate(&self) {
                if !self.ready.load(Ordering::SeqCst) {
                    self.desired_epoch.fetch_add(1, Ordering::SeqCst);
                    self.wake_notify.notify_one();
                }
            }

            pub fn is_ready(&self) -> bool {
                self.ready.load(Ordering::Relaxed)
            }

            fn make_target(mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) -> MoveTarget {
                MoveTarget {
                    mon_index: mon.index,
                    mon_left: mon.left,
                    mon_top: mon.top,
                    mon_width: mon.width,
                    mon_height: mon.height,
                    x_norm,
                    y_norm,
                }
            }

            pub fn move_mouse(&self, mon: &MonitorDescriptor, x_norm: f64, y_norm: f64) -> bool {
                if !self.is_ready() {
                    return false;
                }
                *self.latest_move.lock().unwrap() = Some(Self::make_target(mon, x_norm, y_norm));
                self.wake_notify.notify_one();
                true
            }

            pub fn mouse_button(
                &self,
                mon: &MonitorDescriptor,
                button: MouseBtn,
                down: bool,
                x_norm: f64,
                y_norm: f64,
            ) -> Option<i32> {
                if !self.is_ready() {
                    return None;
                }
                let evdev_btn = match button {
                    MouseBtn::Left => BTN_LEFT,
                    MouseBtn::Right => BTN_RIGHT,
                    MouseBtn::Middle => BTN_MIDDLE,
                };
                self.cmd_tx
                    .send(PortalCmd::Button {
                        target: Some(Self::make_target(mon, x_norm, y_norm)),
                        evdev_btn,
                        pressed: down,
                    })
                    .ok()?;
                Some(evdev_btn)
            }

            pub fn release_button_raw(&self, evdev_btn: i32) {
                if self.is_ready() {
                    let _ = self.cmd_tx.send(PortalCmd::Button {
                        target: None,
                        evdev_btn,
                        pressed: false,
                    });
                }
            }

            pub fn scroll(&self, horizontal: bool, steps: i32) -> bool {
                if !self.is_ready() || steps == 0 {
                    return false;
                }
                self.cmd_tx
                    .send(PortalCmd::Scroll { horizontal, steps })
                    .is_ok()
            }

            pub fn key(&self, evdev_code: i32, down: bool) -> bool {
                if !self.is_ready() {
                    return false;
                }
                self.cmd_tx
                    .send(PortalCmd::Key {
                        evdev_code,
                        pressed: down,
                    })
                    .is_ok()
            }
        }
    }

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

    /// macOS (原生 CGEvent 鼠标 + Enigo 键盘) 与 Linux (Wayland Portal + X11 XTest 双引擎) 跨平台键鼠注入器
    #[derive(Default)]
    pub struct InputInjector {
        enigo: Option<Enigo>,
        last_enigo_retry: Option<Instant>,
        held_keys: HashSet<Key>,
        #[cfg(not(target_os = "macos"))]
        held_mouse: HashSet<Button>,
        #[cfg(target_os = "linux")]
        portal_held_keys: HashSet<i32>,
        #[cfg(target_os = "linux")]
        portal_held_buttons: HashSet<i32>,
        #[cfg(target_os = "macos")]
        mac_mouse: mac_mouse::MacMouseInjector,
    }

    impl InputInjector {
        pub fn new() -> Self {
            #[cfg(target_os = "linux")]
            if let Some(portal) = linux_wayland_portal::global_portal() {
                portal.request_activate();
            }

            let should_prompt = !PROMPTED_PERMISSION_ONCE.swap(true, Ordering::SeqCst);
            let settings = Settings {
                linux_delay: 0,
                open_prompt_to_get_permissions: should_prompt,
                ..Settings::default()
            };
            Self {
                enigo: Enigo::new(&settings).ok(),
                last_enigo_retry: Some(Instant::now()),
                held_keys: HashSet::new(),
                #[cfg(not(target_os = "macos"))]
                held_mouse: HashSet::new(),
                #[cfg(target_os = "linux")]
                portal_held_keys: HashSet::new(),
                #[cfg(target_os = "linux")]
                portal_held_buttons: HashSet::new(),
                #[cfg(target_os = "macos")]
                mac_mouse: mac_mouse::MacMouseInjector::default(),
            }
        }

        pub fn last_outcome(&self) -> InjectOutcome {
            InjectOutcome::Ok
        }

        /// 懒加载节流重试连接：
        /// - 绝不在每次鼠标移动时重复触发 macOS 系统授权弹窗；
        /// - Linux X11 下若 XServer 连接曾异常断开，也会在 1.5s 节流后自动重连恢复。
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
                        linux_delay: 0,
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
                #[cfg(target_os = "linux")]
                if let Some(portal) = linux_wayland_portal::global_portal() {
                    if portal.move_mouse(mon, x_norm, y_norm) {
                        return;
                    }
                }

                let (x, y) = Self::norm_to_screen_point(mon, x_norm, y_norm);
                let failed = if let Some(e) = self.ensure_enigo() {
                    e.move_mouse(x, y, Coordinate::Abs).is_err()
                } else {
                    false
                };
                if failed {
                    self.enigo = None;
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
                #[cfg(target_os = "linux")]
                if let Some(portal) = linux_wayland_portal::global_portal() {
                    if let Some(evdev_btn) = portal.mouse_button(mon, button, down, x_norm, y_norm)
                    {
                        if down {
                            self.portal_held_buttons.insert(evdev_btn);
                        } else {
                            self.portal_held_buttons.remove(&evdev_btn);
                        }
                        return;
                    }
                }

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
                let failed = if let Some(e) = self.ensure_enigo() {
                    e.move_mouse(x, y, Coordinate::Abs).is_err() || e.button(btn, dir).is_err()
                } else {
                    false
                };
                if failed {
                    self.enigo = None;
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
                // 协议中 delta_y: 向上滚为 +120，向下滚为 -120；Linux Vertical 正数为向下滚，负数为向上滚
                let v_steps = if delta_y == 0 {
                    0
                } else {
                    let raw = -delta_y / 120;
                    if raw != 0 {
                        raw.clamp(-10, 10)
                    } else {
                        -delta_y.signum()
                    }
                };
                let h_steps = if delta_x == 0 {
                    0
                } else {
                    let raw = delta_x / 120;
                    if raw != 0 {
                        raw.clamp(-10, 10)
                    } else {
                        delta_x.signum()
                    }
                };

                #[cfg(target_os = "linux")]
                if let Some(portal) = linux_wayland_portal::global_portal() {
                    if portal.is_ready() {
                        if v_steps != 0 {
                            let _ = portal.scroll(false, v_steps);
                        }
                        if h_steps != 0 {
                            let _ = portal.scroll(true, h_steps);
                        }
                        return;
                    }
                }

                let failed = if let Some(e) = self.ensure_enigo() {
                    let mut err = false;
                    if v_steps != 0 && e.scroll(v_steps, Axis::Vertical).is_err() {
                        err = true;
                    }
                    if h_steps != 0 && e.scroll(h_steps, Axis::Horizontal).is_err() {
                        err = true;
                    }
                    err
                } else {
                    false
                };
                if failed {
                    self.enigo = None;
                }
            }
        }

        pub fn key_event(&mut self, dom_code: &str, down: bool) {
            #[cfg(target_os = "linux")]
            if let Some(portal) = linux_wayland_portal::global_portal() {
                if portal.is_ready() {
                    if let Some(evdev) = super::dom_code_to_linux_evdev(dom_code) {
                        if portal.key(evdev, down) {
                            if down {
                                self.portal_held_keys.insert(evdev);
                            } else {
                                self.portal_held_keys.remove(&evdev);
                            }
                            return;
                        }
                    }
                }
            }

            let Some(key) = dom_code_to_enigo_key(dom_code) else {
                return;
            };
            if down {
                self.held_keys.insert(key);
            } else {
                self.held_keys.remove(&key);
            }
            let dir = if down { Press } else { Release };
            let failed = if let Some(e) = self.ensure_enigo() {
                e.key(key, dir).is_err()
            } else {
                false
            };
            if failed {
                self.enigo = None;
            }
        }

        pub fn special_combo(&mut self, combo: &str) {
            #[cfg(target_os = "linux")]
            if let Some(portal) = linux_wayland_portal::global_portal() {
                if portal.is_ready() {
                    match combo {
                        "win_d" => {
                            // Super + D (125 + 32)
                            let _ = portal.key(125, true);
                            let _ = portal.key(32, true);
                            let _ = portal.key(32, false);
                            let _ = portal.key(125, false);
                            return;
                        }
                        "alt_tab" => {
                            // Alt + Tab (56 + 15)
                            let _ = portal.key(56, true);
                            let _ = portal.key(15, true);
                            let _ = portal.key(15, false);
                            let _ = portal.key(56, false);
                            return;
                        }
                        "task_mgr" => {
                            // Ctrl + Shift + Esc (29 + 42 + 1)
                            let _ = portal.key(29, true);
                            let _ = portal.key(42, true);
                            let _ = portal.key(1, true);
                            let _ = portal.key(1, false);
                            let _ = portal.key(42, false);
                            let _ = portal.key(29, false);
                            return;
                        }
                        "lock" => {
                            // Super + L (125 + 38)
                            let _ = portal.key(125, true);
                            let _ = portal.key(38, true);
                            let _ = portal.key(38, false);
                            let _ = portal.key(125, false);
                            return;
                        }
                        _ => {}
                    }
                }
            }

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
            #[cfg(target_os = "linux")]
            if let Some(portal) = linux_wayland_portal::global_portal() {
                for evdev_k in self.portal_held_keys.drain() {
                    let _ = portal.key(evdev_k, false);
                }
                for evdev_b in self.portal_held_buttons.drain() {
                    portal.release_button_raw(evdev_b);
                }
            }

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

/// 将浏览器 DOM `KeyboardEvent.code` 映射为 Linux 内核标准 Evdev 键码 (`<linux/input-event-codes.h>`)
#[cfg(any(target_os = "linux", test))]
pub(crate) fn dom_code_to_linux_evdev(code: &str) -> Option<i32> {
    let ev = match code {
        "Escape" => 1,
        "Digit1" => 2,
        "Digit2" => 3,
        "Digit3" => 4,
        "Digit4" => 5,
        "Digit5" => 6,
        "Digit6" => 7,
        "Digit7" => 8,
        "Digit8" => 9,
        "Digit9" => 10,
        "Digit0" => 11,
        "Minus" => 12,
        "Equal" => 13,
        "Backspace" => 14,
        "Tab" => 15,
        "KeyQ" => 16,
        "KeyW" => 17,
        "KeyE" => 18,
        "KeyR" => 19,
        "KeyT" => 20,
        "KeyY" => 21,
        "KeyU" => 22,
        "KeyI" => 23,
        "KeyO" => 24,
        "KeyP" => 25,
        "BracketLeft" => 26,
        "BracketRight" => 27,
        "Enter" => 28,
        "ControlLeft" => 29,
        "KeyA" => 30,
        "KeyS" => 31,
        "KeyD" => 32,
        "KeyF" => 33,
        "KeyG" => 34,
        "KeyH" => 35,
        "KeyJ" => 36,
        "KeyK" => 37,
        "KeyL" => 38,
        "Semicolon" => 39,
        "Quote" => 40,
        "Backquote" => 41,
        "ShiftLeft" => 42,
        "Backslash" => 43,
        "KeyZ" => 44,
        "KeyX" => 45,
        "KeyC" => 46,
        "KeyV" => 47,
        "KeyB" => 48,
        "KeyN" => 49,
        "KeyM" => 50,
        "Comma" => 51,
        "Period" => 52,
        "Slash" => 53,
        "ShiftRight" => 54,
        "NumpadMultiply" => 55,
        "AltLeft" => 56,
        "Space" => 57,
        "CapsLock" => 58,
        "F1" => 59,
        "F2" => 60,
        "F3" => 61,
        "F4" => 62,
        "F5" => 63,
        "F6" => 64,
        "F7" => 65,
        "F8" => 66,
        "F9" => 67,
        "F10" => 68,
        "NumLock" => 69,
        "ScrollLock" => 70,
        "Numpad7" => 71,
        "Numpad8" => 72,
        "Numpad9" => 73,
        "NumpadSubtract" => 74,
        "Numpad4" => 75,
        "Numpad5" => 76,
        "Numpad6" => 77,
        "NumpadAdd" => 78,
        "Numpad1" => 79,
        "Numpad2" => 80,
        "Numpad3" => 81,
        "Numpad0" => 82,
        "NumpadDecimal" => 83,
        "F11" => 87,
        "F12" => 88,
        "NumpadEnter" => 96,
        "ControlRight" => 97,
        "NumpadDivide" => 98,
        "PrintScreen" => 99,
        "AltRight" => 100,
        "Home" => 102,
        "ArrowUp" => 103,
        "PageUp" => 104,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "End" => 107,
        "ArrowDown" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        "Pause" => 119,
        "MetaLeft" | "OSLeft" => 125,
        "MetaRight" | "OSRight" => 126,
        "ContextMenu" => 127,
        _ => return None,
    };
    Some(ev)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_linux_evdev_key_mapping() {
        assert_eq!(dom_code_to_linux_evdev("Escape"), Some(1));
        assert_eq!(dom_code_to_linux_evdev("KeyA"), Some(30));
        assert_eq!(dom_code_to_linux_evdev("KeyZ"), Some(44));
        assert_eq!(dom_code_to_linux_evdev("Enter"), Some(28));
        assert_eq!(dom_code_to_linux_evdev("ControlLeft"), Some(29));
        assert_eq!(dom_code_to_linux_evdev("MetaLeft"), Some(125));
        assert_eq!(dom_code_to_linux_evdev("ArrowDown"), Some(108));
        assert_eq!(dom_code_to_linux_evdev("UnknownKey"), None);
    }
}
