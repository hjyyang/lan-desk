#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod capture;
mod client;
mod clipboard;
mod discovery;
mod input;
mod protocol;
mod server;
mod transfer;

use autostart::{
    is_autostart_enabled, is_autostart_launch, set_autostart_enabled,
    sync_autostart_path_if_enabled,
};
use capture::init_dpi_awareness;
use client::{RemoteClientManager, SessionConnectedPayload};
use discovery::{
    default_close_action, get_lan_ipv4_and_broadcasts, DiscoveryService, LocalHostConfig,
    PeerDevice,
};
use protocol::{ControlMessage, MouseBtn, SERVICE_PORT};
use serde::{Deserialize, Serialize};
use server::{ActiveHostSessionInfo, HostServer};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use tauri::{
    ipc::Response,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, Window, WindowEvent, Wry,
};
use tauri_plugin_updater::UpdaterExt;
use uuid::Uuid;

struct AppState {
    host_cfg: Arc<RwLock<LocalHostConfig>>,
    discovery: Option<DiscoveryService>,
    host_server: HostServer,
    client: RemoteClientManager,
    is_secondary_instance: bool,
    allow_exit: AtomicBool,
    close_dialog_open: AtomicBool,
    tray_available: AtomicBool,
    tray_autostart_item: Option<CheckMenuItem<Wry>>,
    taskbar_watcher_active: Arc<AtomicBool>,
    pending_update: tokio::sync::Mutex<Option<tauri_plugin_updater::Update>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSettings {
    device_id: String,
    device_name: String,
    allow_remote: bool,
    pin: String,
    receive_dir: String,
    sync_clipboard: bool,
    #[serde(default = "default_close_action")]
    close_action: String,
}

fn settings_file_path() -> PathBuf {
    let base = dirs::config_dir().unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("LANDesk");
    let _ = fs::create_dir_all(&dir);
    dir.join("settings.json")
}

fn default_receive_dir() -> String {
    let base = dirs::desktop_dir()
        .or_else(dirs::download_dir)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("LANDesk接收文件").to_string_lossy().to_string()
}

fn load_or_create_config() -> LocalHostConfig {
    let path = settings_file_path();
    let fallback_host = if cfg!(target_os = "macos") {
        "Mac"
    } else if cfg!(target_os = "linux") {
        "Linux-PC"
    } else {
        "Windows-PC"
    };
    let default_name = hostname::get()
        .ok()
        .and_then(|s| s.into_string().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_host.to_string());

    if let Ok(raw) = fs::read_to_string(&path) {
        if let Ok(saved) = serde_json::from_str::<PersistedSettings>(&raw) {
            return LocalHostConfig {
                device_id: saved.device_id,
                device_name: saved.device_name,
                service_port: SERVICE_PORT,
                allow_remote: saved.allow_remote,
                pin: saved.pin,
                receive_dir: saved.receive_dir,
                sync_clipboard: saved.sync_clipboard,
                close_action: normalize_close_action(&saved.close_action),
            };
        }
    }

    let cfg = LocalHostConfig {
        device_id: Uuid::new_v4().to_string(),
        device_name: default_name,
        service_port: SERVICE_PORT,
        allow_remote: true,
        pin: String::new(),
        receive_dir: default_receive_dir(),
        sync_clipboard: true,
        close_action: default_close_action(),
    };
    save_config(&cfg);
    cfg
}

fn normalize_close_action(raw: &str) -> String {
    match raw.trim() {
        "minimize" => "minimize".to_string(),
        "exit" => "exit".to_string(),
        _ => "ask".to_string(),
    }
}

fn save_config(cfg: &LocalHostConfig) {
    let persisted = PersistedSettings {
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        allow_remote: cfg.allow_remote,
        pin: cfg.pin.clone(),
        receive_dir: cfg.receive_dir.clone(),
        sync_clipboard: cfg.sync_clipboard,
        close_action: normalize_close_action(&cfg.close_action),
    };
    if let Ok(json) = serde_json::to_string_pretty(&persisted) {
        let _ = fs::write(settings_file_path(), json);
    }
}

#[derive(Serialize)]
struct LocalStatusResponse {
    config: LocalHostConfig,
    lan_ips: Vec<String>,
    active_host_sessions: Vec<ActiveHostSessionInfo>,
    autostart: bool,
}

#[tauri::command]
fn get_local_status(state: State<'_, AppState>) -> LocalStatusResponse {
    let cfg = state.host_cfg.read().unwrap().clone();
    let (lan_ips, _) = get_lan_ipv4_and_broadcasts();
    let active_host_sessions = state.host_server.list_sessions();
    LocalStatusResponse {
        config: cfg,
        lan_ips,
        active_host_sessions,
        autostart: is_autostart_enabled(),
    }
}

#[tauri::command]
fn get_autostart() -> bool {
    is_autostart_enabled()
}

#[tauri::command]
fn set_autostart(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<bool, String> {
    let actual = set_autostart_enabled(enabled)?;
    if let Some(item) = state.tray_autostart_item.as_ref() {
        let _ = item.set_checked(actual);
    }
    let _ = app.emit("autostart-updated", actual);
    Ok(actual)
}

#[tauri::command]
fn update_local_config(
    state: State<'_, AppState>,
    device_name: String,
    allow_remote: bool,
    pin: String,
    receive_dir: String,
    sync_clipboard: bool,
    close_action: Option<String>,
) -> Result<LocalHostConfig, String> {
    let updated = {
        let mut cfg = state.host_cfg.write().unwrap();
        if !device_name.trim().is_empty() {
            cfg.device_name = device_name.trim().to_string();
        }
        cfg.allow_remote = allow_remote;
        cfg.pin = pin.trim().to_string();
        if !receive_dir.trim().is_empty() {
            cfg.receive_dir = receive_dir.trim().to_string();
        }
        cfg.sync_clipboard = sync_clipboard;
        if let Some(action) = close_action {
            cfg.close_action = normalize_close_action(&action);
        }
        if !state.is_secondary_instance {
            save_config(&cfg);
        }
        cfg.clone()
    };

    state.client.set_clipboard_sync(sync_clipboard);
    if let Some(disc) = state.discovery.as_ref() {
        disc.trigger_probe();
    }
    Ok(updated)
}

#[tauri::command]
fn get_discovered_peers(state: State<'_, AppState>) -> Vec<PeerDevice> {
    state
        .discovery
        .as_ref()
        .map(|d| d.list_peers())
        .unwrap_or_default()
}

#[tauri::command]
fn refresh_discovery(state: State<'_, AppState>) {
    if let Some(disc) = state.discovery.as_ref() {
        disc.trigger_probe();
    }
}

#[tauri::command]
fn kick_host_session(state: State<'_, AppState>, session_id: String) {
    state.host_server.kick_session(&session_id);
}

#[tauri::command]
fn open_receive_dir(state: State<'_, AppState>) -> Result<(), String> {
    let dir = state.host_cfg.read().unwrap().receive_dir.clone();
    fs::create_dir_all(&dir).map_err(|e| format!("创建目录失败: {e}"))?;

    #[cfg(target_os = "windows")]
    let opener = "explorer";
    #[cfg(target_os = "macos")]
    let opener = "open";
    #[cfg(all(unix, not(target_os = "macos")))]
    let opener = "xdg-open";

    Command::new(opener)
        .arg(&dir)
        .spawn()
        .map_err(|e| format!("打开文件夹失败: {e}"))?;
    Ok(())
}

#[tauri::command]
async fn pick_receive_dir() -> Option<String> {
    rfd::AsyncFileDialog::new()
        .set_title("选择接收文件的保存目录")
        .pick_folder()
        .await
        .map(|h| h.path().to_string_lossy().to_string())
}

#[tauri::command]
async fn connect_remote(
    app: AppHandle,
    state: State<'_, AppState>,
    target_ip: String,
    target_port: u16,
    pin: String,
) -> Result<SessionConnectedPayload, String> {
    state
        .client
        .connect_remote(app, state.host_cfg.clone(), target_ip, target_port, pin)
        .await
}

#[tauri::command]
async fn disconnect_remote(state: State<'_, AppState>) -> Result<(), String> {
    state.client.disconnect().await;
    Ok(())
}

#[tauri::command]
async fn wait_next_frame(state: State<'_, AppState>, last_seq: u32) -> Result<Response, String> {
    let bytes = state.client.wait_next_frame(last_seq).await?;
    Ok(Response::new(bytes))
}

#[tauri::command]
fn send_mouse_move(state: State<'_, AppState>, x_norm: f64, y_norm: f64) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::MouseMove { x_norm, y_norm })
}

#[tauri::command]
fn send_mouse_button(
    state: State<'_, AppState>,
    button: MouseBtn,
    down: bool,
    x_norm: f64,
    y_norm: f64,
) -> Result<(), String> {
    state.client.send_control_fast(ControlMessage::MouseButton {
        button,
        down,
        x_norm,
        y_norm,
    })
}

#[tauri::command]
fn send_mouse_wheel(
    state: State<'_, AppState>,
    delta_x: i32,
    delta_y: i32,
) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::MouseWheel { delta_x, delta_y })
}

#[tauri::command]
fn send_key_event(state: State<'_, AppState>, code: String, down: bool) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::KeyEvent { code, down })
}

#[tauri::command]
fn send_special_combo(state: State<'_, AppState>, combo: String) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::SpecialKeyCombo { combo })
}

#[tauri::command]
fn push_local_clipboard_now(state: State<'_, AppState>) {
    state.client.push_local_clipboard_now();
}

const BTN_MINIMIZE_TEXT: &str = "最小化到托盘";
const BTN_EXIT_TEXT: &str = "退出程序";
const BTN_CANCEL_TEXT: &str = "取消";
const CLOSE_DIALOG_TITLE: &str = "提示";
const CLOSE_DIALOG_DESC: &str = "您点击了关闭按钮，您确定:";
const CLOSE_REMEMBER_TEXT: &str = "记住我的选择";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseChoice {
    MinimizeToTray,
    ExitApp,
    Cancel,
}

fn persist_remembered_close_action(app: &AppHandle, action: &str) {
    if let Some(state) = app.try_state::<AppState>() {
        let updated = {
            let mut cfg = state.host_cfg.write().unwrap();
            cfg.close_action = normalize_close_action(action);
            if !state.is_secondary_instance {
                save_config(&cfg);
            }
            cfg.clone()
        };
        let _ = app.emit("local-config-updated", updated);
    }
}

fn handle_close_choice(window: &Window, app: &AppHandle, choice: CloseChoice, remember: bool) {
    match choice {
        CloseChoice::MinimizeToTray => {
            if remember {
                persist_remembered_close_action(app, "minimize");
            }
            hide_window_to_tray(window);
        }
        CloseChoice::ExitApp => {
            if remember {
                persist_remembered_close_action(app, "exit");
            }
            spawn_confirm_exit(app.clone());
        }
        CloseChoice::Cancel => {}
    }
}

fn restore_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        if win.is_minimized().unwrap_or(false) {
            let _ = win.unminimize();
        }
        let _ = win.set_focus();
    }
}

fn hide_window_to_tray(window: &Window) {
    if window.is_fullscreen().unwrap_or(false) {
        let _ = window.set_fullscreen(false);
    }
    let has_tray = window
        .try_state::<AppState>()
        .map(|s| s.tray_available.load(Ordering::SeqCst))
        .unwrap_or(false);
    if has_tray {
        let _ = window.hide();
    } else {
        let _ = window.minimize();
    }
}

fn setup_system_tray(app: &tauri::App) -> tauri::Result<CheckMenuItem<Wry>> {
    let show_item = MenuItem::with_id(app, "tray_show", "显示主窗口", true, None::<&str>)?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        "tray_autostart",
        "开机自启动",
        true,
        is_autostart_enabled(),
        None::<&str>,
    )?;
    let update_item = MenuItem::with_id(app, "tray_update", "检查更新", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出应用", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[&show_item, &autostart_item, &update_item, &sep, &quit_item],
    )?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("LAN Desk · 局域网高速远控")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_show" => restore_main_window(app),
            "tray_autostart" => {
                let target = !is_autostart_enabled();
                match set_autostart_enabled(target) {
                    Ok(actual) => {
                        if let Some(st) = app.try_state::<AppState>() {
                            if let Some(item) = st.tray_autostart_item.as_ref() {
                                let _ = item.set_checked(actual);
                            }
                        }
                        let _ = app.emit("autostart-updated", actual);
                    }
                    Err(_) => {
                        if let Some(st) = app.try_state::<AppState>() {
                            if let Some(item) = st.tray_autostart_item.as_ref() {
                                let _ = item.set_checked(is_autostart_enabled());
                            }
                        }
                    }
                }
            }
            "tray_update" => {
                restore_main_window(app);
                let _ = app.emit("tray-check-update", ());
            }
            "tray_quit" => spawn_confirm_exit(app.clone()),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| match event {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => {
                restore_main_window(tray.app_handle());
            }
            _ => {}
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(autostart_item)
}

fn spawn_confirm_exit(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        if let Some(state) = app.try_state::<AppState>() {
            state.allow_exit.store(true, Ordering::SeqCst);
            state.client.disconnect().await;
        }
        app.exit(0);
    });
}

#[cfg(target_os = "windows")]
fn show_windows_command_link_close_dialog(parent_hwnd_isize: isize) -> (CloseChoice, bool) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HWND};
    use windows::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TASKDIALOG_BUTTON,
        TDF_ALLOW_DIALOG_CANCELLATION, TDF_POSITION_RELATIVE_TO_WINDOW, TDF_USE_COMMAND_LINKS,
        TD_INFORMATION_ICON,
    };

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    const ID_MINIMIZE: i32 = 1001;
    const ID_EXIT: i32 = 1002;
    const ID_CANCEL: i32 = 1003;

    let title_w = to_wide(CLOSE_DIALOG_TITLE);
    let content_w = to_wide(CLOSE_DIALOG_DESC);
    let verify_w = to_wide(CLOSE_REMEMBER_TEXT);
    let btn_min_w = to_wide(BTN_MINIMIZE_TEXT);
    let btn_exit_w = to_wide(BTN_EXIT_TEXT);
    let btn_cancel_w = to_wide(BTN_CANCEL_TEXT);

    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: ID_MINIMIZE,
            pszButtonText: PCWSTR(btn_min_w.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: ID_EXIT,
            pszButtonText: PCWSTR(btn_exit_w.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: ID_CANCEL,
            pszButtonText: PCWSTR(btn_cancel_w.as_ptr()),
        },
    ];

    let mut flags = TDF_USE_COMMAND_LINKS | TDF_ALLOW_DIALOG_CANCELLATION;
    if parent_hwnd_isize != 0 {
        flags |= TDF_POSITION_RELATIVE_TO_WINDOW;
    }

    let config = TASKDIALOGCONFIG {
        cbSize: std::mem::size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: HWND(parent_hwnd_isize as *mut core::ffi::c_void),
        dwFlags: flags,
        pszWindowTitle: PCWSTR(title_w.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_INFORMATION_ICON,
        },
        pszContent: PCWSTR(content_w.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: ID_MINIMIZE,
        pszVerificationText: PCWSTR(verify_w.as_ptr()),
        ..Default::default()
    };

    let mut pressed_button: i32 = 0;
    let mut verification_checked = BOOL::from(false);

    let res = unsafe {
        TaskDialogIndirect(
            &config,
            Some(&mut pressed_button),
            None,
            Some(&mut verification_checked),
        )
    };

    if res.is_err() {
        return (CloseChoice::Cancel, false);
    }

    let remember = verification_checked.as_bool();
    let choice = match pressed_button {
        ID_MINIMIZE => CloseChoice::MinimizeToTray,
        ID_EXIT => CloseChoice::ExitApp,
        _ => CloseChoice::Cancel,
    };
    (choice, remember)
}

fn prompt_native_close_dialog(window: &Window) {
    let Some(state) = window.try_state::<AppState>() else {
        return;
    };

    let saved_action = state.host_cfg.read().unwrap().close_action.clone();
    match saved_action.as_str() {
        "minimize" => {
            hide_window_to_tray(window);
            return;
        }
        "exit" => {
            spawn_confirm_exit(window.app_handle().clone());
            return;
        }
        _ => {}
    }

    if state
        .close_dialog_open
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }

    if !window.is_visible().unwrap_or(true) {
        let _ = window.show();
    }
    if window.is_minimized().unwrap_or(false) {
        let _ = window.unminimize();
    }
    let _ = window.set_focus();

    #[cfg(target_os = "windows")]
    {
        let win = window.clone();
        let app = window.app_handle().clone();
        let parent_hwnd_isize = window.hwnd().ok().map(|h| h.0 as isize).unwrap_or(0);

        std::thread::spawn(move || {
            let (choice, remember) = show_windows_command_link_close_dialog(parent_hwnd_isize);
            if let Some(st) = app.try_state::<AppState>() {
                st.close_dialog_open.store(false, Ordering::SeqCst);
            }
            handle_close_choice(&win, &app, choice, remember);
        });
    }

    #[cfg(target_os = "macos")]
    {
        let win = window.clone();
        let app = window.app_handle().clone();
        let dialog = rfd::AsyncMessageDialog::new()
            .set_parent(&win)
            .set_level(rfd::MessageLevel::Info)
            .set_title(CLOSE_DIALOG_TITLE)
            .set_description(CLOSE_DIALOG_DESC)
            .set_buttons(rfd::MessageButtons::YesNoCancelCustom(
                BTN_MINIMIZE_TEXT.to_string(),
                BTN_EXIT_TEXT.to_string(),
                BTN_CANCEL_TEXT.to_string(),
            ));

        tauri::async_runtime::spawn(async move {
            let result = dialog.show().await;
            if let Some(st) = app.try_state::<AppState>() {
                st.close_dialog_open.store(false, Ordering::SeqCst);
            }
            let choice = match result {
                rfd::MessageDialogResult::Custom(ref text) if text == BTN_MINIMIZE_TEXT => {
                    CloseChoice::MinimizeToTray
                }
                rfd::MessageDialogResult::Yes => CloseChoice::MinimizeToTray,
                rfd::MessageDialogResult::Custom(ref text) if text == BTN_EXIT_TEXT => {
                    CloseChoice::ExitApp
                }
                rfd::MessageDialogResult::No => CloseChoice::ExitApp,
                _ => CloseChoice::Cancel,
            };
            handle_close_choice(&win, &app, choice, false);
        });
    }

    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::*;

        let win = window.clone();
        let app_cb = window.app_handle().clone();
        if window
            .app_handle()
            .run_on_main_thread(move || {
                let parent = win.gtk_window().ok();
                let dialog = gtk::MessageDialog::new(
                    parent.as_ref(),
                    gtk::DialogFlags::MODAL | gtk::DialogFlags::DESTROY_WITH_PARENT,
                    gtk::MessageType::Info,
                    gtk::ButtonsType::None,
                    CLOSE_DIALOG_DESC,
                );
                dialog.set_title(CLOSE_DIALOG_TITLE);
                dialog.set_default_width(360);

                let area = dialog.content_area();
                let btn_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
                btn_box.set_margin_start(18);
                btn_box.set_margin_end(18);
                btn_box.set_margin_bottom(10);

                let btn_min = gtk::Button::with_label(&format!("→  {BTN_MINIMIZE_TEXT}"));
                btn_min.set_height_request(40);
                let btn_exit = gtk::Button::with_label(&format!("→  {BTN_EXIT_TEXT}"));
                btn_exit.set_height_request(40);
                let btn_cancel = gtk::Button::with_label(&format!("→  {BTN_CANCEL_TEXT}"));
                btn_cancel.set_height_request(40);
                let remember_chk = gtk::CheckButton::with_label(CLOSE_REMEMBER_TEXT);
                remember_chk.set_margin_top(4);

                let dlg_min = dialog.clone();
                btn_min.connect_clicked(move |_| {
                    dlg_min.response(gtk::ResponseType::Yes);
                });
                let dlg_exit = dialog.clone();
                btn_exit.connect_clicked(move |_| {
                    dlg_exit.response(gtk::ResponseType::No);
                });
                let dlg_cancel = dialog.clone();
                btn_cancel.connect_clicked(move |_| {
                    dlg_cancel.response(gtk::ResponseType::Cancel);
                });

                btn_box.pack_start(&btn_min, false, false, 0);
                btn_box.pack_start(&btn_exit, false, false, 0);
                btn_box.pack_start(&btn_cancel, false, false, 0);
                btn_box.pack_start(&remember_chk, false, false, 0);
                area.pack_start(&btn_box, false, false, 0);

                let win_cb = win.clone();
                dialog.connect_response(move |dlg, resp| {
                    let remember = remember_chk.is_active();
                    unsafe {
                        dlg.destroy();
                    }
                    if let Some(st) = app_cb.try_state::<AppState>() {
                        st.close_dialog_open.store(false, Ordering::SeqCst);
                    }
                    let choice = match resp {
                        gtk::ResponseType::Yes => CloseChoice::MinimizeToTray,
                        gtk::ResponseType::No => CloseChoice::ExitApp,
                        _ => CloseChoice::Cancel,
                    };
                    handle_close_choice(&win_cb, &app_cb, choice, remember);
                });
                dialog.show_all();
                btn_min.grab_focus();
            })
            .is_err()
        {
            state.close_dialog_open.store(false, Ordering::SeqCst);
        }
    }
}

#[tauri::command]
fn select_remote_monitor(state: State<'_, AppState>, index: usize) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::SelectMonitor { index })
}

#[tauri::command]
fn set_remote_stream_config(
    state: State<'_, AppState>,
    fps: u32,
    quality: u8,
    scale_percent: u8,
) -> Result<(), String> {
    state
        .client
        .send_control_fast(ControlMessage::SetStreamConfig {
            fps,
            quality,
            scale_percent,
        })
}

#[tauri::command]
async fn pick_and_send_files_in_session(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("选择要发送到远程电脑的文件")
        .pick_files()
        .await;
    let Some(files) = picked else {
        return Ok(0);
    };
    let paths: Vec<PathBuf> = files.into_iter().map(|f| f.path().to_path_buf()).collect();
    let count = paths.len();
    if count > 0 {
        state.client.send_files_in_session(app, paths).await?;
    }
    Ok(count)
}

#[tauri::command]
async fn send_dropped_files_in_session(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<usize, String> {
    let valid_paths: Vec<PathBuf> = paths
        .into_iter()
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .collect();
    let count = valid_paths.len();
    if count > 0 {
        state.client.send_files_in_session(app, valid_paths).await?;
    }
    Ok(count)
}

#[tauri::command]
async fn pick_and_send_files_standalone(
    app: AppHandle,
    state: State<'_, AppState>,
    target_ip: String,
    target_port: u16,
    pin: String,
) -> Result<usize, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("选择要发送给该局域网设备的文件")
        .pick_files()
        .await;
    let Some(files) = picked else {
        return Ok(0);
    };
    let paths: Vec<PathBuf> = files.into_iter().map(|f| f.path().to_path_buf()).collect();
    let count = paths.len();
    if count > 0 {
        RemoteClientManager::send_files_standalone(
            app,
            state.host_cfg.clone(),
            target_ip,
            target_port,
            pin,
            paths,
        )
        .await?;
    }
    Ok(count)
}

#[derive(Debug, Clone, Serialize)]
struct UpdateCheckInfo {
    current_version: String,
    version: String,
    notes: String,
    release_url: String,
    portable_url: Option<String>,
    can_auto_install: bool,
}

#[derive(Debug, Clone, Serialize)]
struct UpdateProgressPayload {
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    phase: &'static str,
}

#[tauri::command]
fn get_app_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

#[tauri::command]
async fn check_app_update(
    app: AppHandle,
    state: State<'_, AppState>,
    silent: bool,
) -> Result<Option<UpdateCheckInfo>, String> {
    let timeout_secs = if silent { 6 } else { 15 };
    let updater = match app
        .updater_builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        .build()
    {
        Ok(u) => u,
        Err(e) => {
            return if silent {
                Ok(None)
            } else {
                Err(format!("初始化更新检测失败: {e}"))
            };
        }
    };

    match updater.check().await {
        Ok(Some(update)) => {
            #[cfg(target_os = "linux")]
            let can_auto_install = std::env::var_os("APPIMAGE").is_some();
            #[cfg(not(target_os = "linux"))]
            let can_auto_install = true;

            #[cfg(target_os = "windows")]
            let portable_url = if tauri::utils::platform::bundle_type().is_none() {
                Some(format!(
                    "https://github.com/hjyyang/lan-desk/releases/download/v{0}/LAN.Desk_{0}_x64-portable.exe",
                    update.version
                ))
            } else {
                None
            };
            #[cfg(not(target_os = "windows"))]
            let portable_url: Option<String> = None;

            let info = UpdateCheckInfo {
                current_version: update.current_version.clone(),
                version: update.version.clone(),
                notes: update.body.clone().unwrap_or_default(),
                release_url: format!(
                    "https://github.com/hjyyang/lan-desk/releases/tag/v{}",
                    update.version
                ),
                portable_url,
                can_auto_install,
            };
            *state.pending_update.lock().await = Some(update);
            Ok(Some(info))
        }
        Ok(None) => {
            *state.pending_update.lock().await = None;
            Ok(None)
        }
        Err(e) => {
            if silent {
                Ok(None)
            } else {
                let raw = e.to_string();
                if raw.contains("Could not fetch a valid release JSON") {
                    Err("远端最新 Release 尚未包含自动更新清单 latest.json（可能正在后台打包发布中，请稍后重试或前往 GitHub Releases 下载）".into())
                } else {
                    Err(format!("检查更新失败（请确认当前网络可访问 GitHub）: {raw}"))
                }
            }
        }
    }
}

#[tauri::command]
async fn install_app_update(app: AppHandle, state: State<'_, AppState>) -> Result<(), String> {
    let cached = state.pending_update.lock().await.clone();
    let update = match cached {
        Some(u) => u,
        None => app
            .updater_builder()
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .map_err(|e| format!("初始化更新器失败: {e}"))?
            .check()
            .await
            .map_err(|e| format!("获取更新信息失败: {e}"))?
            .ok_or_else(|| "当前已是最新版本".to_string())?,
    };

    let mut downloaded: u64 = 0;
    let app_for_progress = app.clone();
    let app_for_finish = app.clone();

    let bytes = update
        .download(
            move |chunk_len, total_bytes| {
                downloaded += chunk_len as u64;
                let _ = app_for_progress.emit(
                    "app-update-progress",
                    UpdateProgressPayload {
                        downloaded_bytes: downloaded,
                        total_bytes,
                        phase: "downloading",
                    },
                );
            },
            move || {
                let _ = app_for_finish.emit(
                    "app-update-progress",
                    UpdateProgressPayload {
                        downloaded_bytes: 0,
                        total_bytes: None,
                        phase: "installing",
                    },
                );
            },
        )
        .await
        .map_err(|e| format!("下载或校验更新包失败: {e}"))?;

    // 下载并完成 Ed25519 签名校验后，放行窗口关闭锁并优雅断开连接，避免弹出关闭确认弹窗阻断更新器覆盖
    state.allow_exit.store(true, Ordering::SeqCst);
    state.client.disconnect().await;

    update
        .install(&bytes)
        .map_err(|e| {
            state.allow_exit.store(false, Ordering::SeqCst);
            format!("安装更新包失败: {e}")
        })?;

    // Windows 下 install() 会拉起安装包并自动退出重启；macOS / Linux AppImage 替换完成后主动重启新版本
    #[cfg(not(target_os = "windows"))]
    app.restart();

    #[cfg(target_os = "windows")]
    Ok(())
}

#[cfg(target_os = "windows")]
mod win_taskbar_helper {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tauri::WebviewWindow;
    use windows::core::w;
    use windows::Win32::Foundation::{BOOL, HWND, POINT, RECT};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{ITaskbarList2, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, FindWindowW, GetAncestor, GetCursorPos, GetForegroundWindow, SetWindowPos,
        WindowFromPoint, GA_ROOT, HWND_TOP, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SWP_SHOWWINDOW,
    };

    unsafe fn find_taskbar_for_window(our_hwnd: HWND) -> (Option<HWND>, RECT) {
        let hmon = MonitorFromWindow(our_hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let _ = GetMonitorInfoW(hmon, &mut mi);
        let mon_rc = mi.rcMonitor;

        let primary_tray = FindWindowW(w!("Shell_TrayWnd"), None).ok();
        if let Some(ptray) = primary_tray {
            if !ptray.is_invalid()
                && MonitorFromWindow(ptray, MONITOR_DEFAULTTONEAREST) == hmon
            {
                return (Some(ptray), mon_rc);
            }
        }

        // 多显示器副屏任务栏匹配 (Shell_SecondaryTrayWnd)
        let mut prev = HWND::default();
        while let Ok(sec) = FindWindowExW(None, prev, w!("Shell_SecondaryTrayWnd"), None) {
            if sec.0.is_null() {
                break;
            }
            if MonitorFromWindow(sec, MONITOR_DEFAULTTONEAREST) == hmon {
                return (Some(sec), mon_rc);
            }
            prev = sec;
        }

        (primary_tray.filter(|h| !h.is_invalid()), mon_rc)
    }

    unsafe fn apply_fullscreen_mark(
        our_hwnd: HWND,
        tray_hwnd: Option<HWND>,
        mark_as_fullscreen: bool,
        reorder_z: bool,
    ) {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(tbl) = CoCreateInstance::<_, ITaskbarList2>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
        {
            let _ = tbl.HrInit();
            let _ = tbl.MarkFullscreenWindow(our_hwnd, BOOL(if mark_as_fullscreen { 1 } else { 0 }));
        }

        if !reorder_z {
            return;
        }

        if !mark_as_fullscreen {
            if let Some(tray) = tray_hwnd {
                let _ = SetWindowPos(
                    tray,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
            }
        } else {
            let _ = SetWindowPos(
                our_hwnd,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_taskbar_visible(
        win: WebviewWindow,
        watcher_flag: Arc<AtomicBool>,
        visible: bool,
    ) -> Result<(), String> {
        let raw_hwnd = win.hwnd().map_err(|e| format!("获取窗口句柄失败: {e}"))?.0 as isize;
        let is_fs = win.is_fullscreen().unwrap_or(false);

        unsafe {
            let our_hwnd = HWND(raw_hwnd as *mut c_void);
            let (tray_opt, _) = find_taskbar_for_window(our_hwnd);

            if !visible {
                watcher_flag.store(false, Ordering::SeqCst);
                if is_fs {
                    apply_fullscreen_mark(our_hwnd, tray_opt, true, true);
                } else {
                    apply_fullscreen_mark(our_hwnd, tray_opt, false, false);
                }
                return Ok(());
            }

            if !is_fs {
                return Ok(());
            }

            // 立即将本机系统任务栏置于全屏远控窗口之上，同时保持远控窗口焦点不被抢占
            apply_fullscreen_mark(our_hwnd, tray_opt, false, true);

            if !watcher_flag.swap(true, Ordering::SeqCst) {
                std::thread::spawn(move || {
                    let mut outside_ticks = 0u32;
                    while watcher_flag.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(80));
                        if !watcher_flag.load(Ordering::SeqCst) {
                            break;
                        }

                        let our_h = HWND(raw_hwnd as *mut c_void);
                        if !win.is_fullscreen().unwrap_or(false) {
                            watcher_flag.store(false, Ordering::SeqCst);
                            let (t_opt, _) = find_taskbar_for_window(our_h);
                            apply_fullscreen_mark(our_h, t_opt, false, false);
                            break;
                        }

                        // 若用户点击了任务栏打开了开始菜单、托盘浮窗或切到了其他本地软件，保持任务栏正常显示不强拉远控窗口
                        let fg = GetForegroundWindow();
                        if fg != our_h {
                            outside_ticks = 0;
                            continue;
                        }

                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt).is_err() {
                            continue;
                        }

                        let (t_opt, mon_rc) = find_taskbar_for_window(our_h);
                        let hit_hwnd = WindowFromPoint(pt);
                        let hit_root = if hit_hwnd.0.is_null() {
                            HWND::default()
                        } else {
                            GetAncestor(hit_hwnd, GA_ROOT)
                        };

                        // 当鼠标正悬停在任务栏本体、任务栏窗口缩略图预览或底部 56px 感应区内时，保持任务栏稳定常亮
                        let over_other_shell_ui = !hit_root.0.is_null() && hit_root != our_h;
                        let in_bottom_band = pt.x >= mon_rc.left
                            && pt.x < mon_rc.right
                            && pt.y >= mon_rc.bottom.saturating_sub(56);

                        if over_other_shell_ui || in_bottom_band {
                            outside_ticks = 0;
                        } else {
                            outside_ticks += 1;
                            if outside_ticks >= 3 {
                                watcher_flag.store(false, Ordering::SeqCst);
                                apply_fullscreen_mark(our_h, t_opt, true, true);
                                break;
                            }
                        }
                    }
                });
            }
        }
        Ok(())
    }
}

#[tauri::command]
fn set_local_taskbar_visible(
    app: AppHandle,
    state: State<'_, AppState>,
    visible: bool,
) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        if let Some(win) = app.get_webview_window("main") {
            return win_taskbar_helper::set_taskbar_visible(
                win,
                state.taskbar_watcher_active.clone(),
                visible,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (&app, &state, visible);
    }
    Ok(())
}

#[tauri::command]
fn open_external_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/hjyyang/lan-desk") {
        return Err("不允许打开非官方仓库链接".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &url])
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("打开浏览器失败: {e}"))?;
    }
    Ok(())
}

fn main() {
    init_dpi_awareness();

    // 支持 `--headless` 无界面纯后台被控模式（适合家庭迷你主机/无显示器电脑开机自启常驻）
    if std::env::args().any(|a| a == "--headless") {
        let host_cfg = Arc::new(RwLock::new(load_or_create_config()));
        tauri::async_runtime::block_on(async move {
            let (_server, actual_port) = HostServer::start(None, host_cfg.clone())
                .await
                .expect("启动无头远控服务失败");
            if actual_port != SERVICE_PORT {
                let mut cfg = host_cfg.write().unwrap();
                cfg.service_port = actual_port;
            }
            let disc = DiscoveryService::start(None, host_cfg.clone()).ok();
            if let Some(d) = disc.as_ref() {
                d.trigger_probe();
            }
            println!("LAN Desk Headless Host running on port {actual_port}");
            let _ = tokio::signal::ctrl_c().await;
        });
        return;
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let host_cfg = Arc::new(RwLock::new(load_or_create_config()));
            let handle = app.handle().clone();

            let (host_server, actual_port) = tauri::async_runtime::block_on(async {
                HostServer::start(Some(handle.clone()), host_cfg.clone()).await
            })
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))?;

            let mut is_secondary = false;
            if actual_port != SERVICE_PORT {
                is_secondary = true;
                let mut cfg = host_cfg.write().unwrap();
                cfg.service_port = actual_port;
                cfg.device_id = Uuid::new_v4().to_string();
                cfg.device_name = format!("{} (实例{})", cfg.device_name, actual_port - SERVICE_PORT + 1);
            }

            let discovery = DiscoveryService::start(Some(handle.clone()), host_cfg.clone()).ok();
            if let Some(d) = discovery.as_ref() {
                d.trigger_probe();
            }

            if !is_secondary && !cfg!(debug_assertions) {
                sync_autostart_path_if_enabled();
            }

            let tray_autostart_item = setup_system_tray(app).ok();
            let tray_ok = tray_autostart_item.is_some();
            if let Some(win) = app.get_webview_window("main") {
                if let Some(icon) = app.default_window_icon().cloned() {
                    let _ = win.set_icon(icon);
                }
                if is_autostart_launch() {
                    if tray_ok {
                        let _ = win.hide();
                    } else {
                        let _ = win.minimize();
                    }
                }
            }

            app.manage(AppState {
                host_cfg,
                discovery,
                host_server,
                client: RemoteClientManager::new(),
                is_secondary_instance: is_secondary,
                allow_exit: AtomicBool::new(false),
                close_dialog_open: AtomicBool::new(false),
                tray_available: AtomicBool::new(tray_ok),
                tray_autostart_item,
                taskbar_watcher_active: Arc::new(AtomicBool::new(false)),
                pending_update: tokio::sync::Mutex::new(None),
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let should_exit = window
                    .try_state::<AppState>()
                    .map(|s| s.allow_exit.load(Ordering::SeqCst))
                    .unwrap_or(false);
                if !should_exit {
                    api.prevent_close();
                    prompt_native_close_dialog(window);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_local_status,
            get_autostart,
            set_autostart,
            update_local_config,
            get_discovered_peers,
            refresh_discovery,
            kick_host_session,
            open_receive_dir,
            pick_receive_dir,
            connect_remote,
            disconnect_remote,
            wait_next_frame,
            send_mouse_move,
            send_mouse_button,
            send_mouse_wheel,
            send_key_event,
            send_special_combo,
            push_local_clipboard_now,
            select_remote_monitor,
            set_remote_stream_config,
            pick_and_send_files_in_session,
            send_dropped_files_in_session,
            pick_and_send_files_standalone,
            get_app_version,
            check_app_update,
            install_app_update,
            set_local_taskbar_visible,
            open_external_url,
        ])
        .build(tauri::generate_context!())
        .expect("构建 LAN Desk 失败")
        .run(|_app_handle, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                restore_main_window(_app_handle);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{enumerate_monitors, ScreenCapturer};
    use crate::protocol::{
        read_packet, write_control, write_packet, FileChunkData, PacketKind, SessionMode,
        WirePacket,
    };
    use tokio::net::TcpStream;

    #[tokio::test]
    async fn test_end_to_end_handshake_capture_and_file_transfer() {
        init_dpi_awareness();
        let monitors = enumerate_monitors();
        assert!(!monitors.is_empty(), "应至少检测到一个显示器");

        // 1. 验证屏幕采集与 JPEG 编码
        let mut cap = ScreenCapturer::new(monitors[0].clone());
        let encoded = cap
            .capture_and_encode(75, 75, 60)
            .expect("抓屏编码不应报错")
            .expect("首帧不应被去重跳过");
        assert!(encoded.jpeg.len() > 100);
        assert_eq!(encoded.jpeg[0], 0xFF);
        assert_eq!(encoded.jpeg[1], 0xD8);

        // 2. 启动真实 HostServer 测试鉴权握手、视频帧流与文件分块接收
        let temp_recv = std::env::temp_dir().join(format!("landesk_test_{}", Uuid::new_v4()));
        let cfg = Arc::new(RwLock::new(LocalHostConfig {
            device_id: Uuid::new_v4().to_string(),
            device_name: "TestHost".into(),
            service_port: 41350,
            allow_remote: true,
            pin: "2468".into(),
            receive_dir: temp_recv.to_string_lossy().to_string(),
            sync_clipboard: false,
            close_action: "ask".into(),
        }));

        let (_srv, port) = HostServer::start(None, cfg.clone())
            .await
            .expect("测试服务端启动失败");

        let stream = TcpStream::connect(format!("127.0.0.1:{port}"))
            .await
            .expect("客户端连接失败");
        let _ = stream.set_nodelay(true);
        let (mut reader, mut writer) = stream.into_split();

        // 发送正确 PIN 码握手
        write_control(
            &mut writer,
            &ControlMessage::AuthRequest {
                client_name: "TestClient".into(),
                client_id: "c1".into(),
                pin: "2468".into(),
                mode: SessionMode::RemoteDesktop,
            },
        )
        .await
        .unwrap();

        let auth_resp = read_packet(&mut reader).await.unwrap();
        match auth_resp {
            WirePacket::Control(ControlMessage::AuthResponse {
                accepted,
                host_name,
                monitors,
                ..
            }) => {
                assert!(accepted);
                assert_eq!(host_name, "TestHost");
                assert!(!monitors.is_empty());
            }
            other => panic!("意外的握手响应: {other:?}"),
        }

        // 读取首帧实时视频包
        let first_video = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let WirePacket::Video(v) = read_packet(&mut reader).await.unwrap() {
                    return v;
                }
            }
        })
        .await
        .expect("等待视频帧超时");
        assert_eq!(&first_video.jpeg[0..2], &[0xFF, 0xD8]);

        // 测试分块文件传输
        let content = b"Hello LAN Desk high-speed file transfer!";
        write_control(
            &mut writer,
            &ControlMessage::FileStart {
                transfer_id: "t-100".into(),
                file_name: "hello_lan.txt".into(),
                total_bytes: content.len() as u64,
            },
        )
        .await
        .unwrap();

        let chunk = FileChunkData::encode("t-100", 0, content);
        write_packet(&mut writer, PacketKind::FileChunk, &chunk)
            .await
            .unwrap();

        write_control(
            &mut writer,
            &ControlMessage::FileComplete {
                transfer_id: "t-100".into(),
            },
        )
        .await
        .unwrap();

        // 等待 FileSavedAck
        let saved_path = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if let WirePacket::Control(ControlMessage::FileSavedAck {
                    success,
                    saved_path,
                    ..
                }) = read_packet(&mut reader).await.unwrap()
                {
                    assert!(success);
                    return saved_path;
                }
            }
        })
        .await
        .expect("等待文件落盘确认超时");

        let disk_bytes = std::fs::read(&saved_path).expect("读取接收文件失败");
        assert_eq!(disk_bytes, content);

        let _ = std::fs::remove_dir_all(&temp_recv);
    }
}
