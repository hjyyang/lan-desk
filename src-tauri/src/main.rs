#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod client;
mod clipboard;
mod discovery;
mod input;
mod protocol;
mod server;
mod transfer;

use capture::init_dpi_awareness;
use client::{RemoteClientManager, SessionConnectedPayload};
use discovery::{get_lan_ipv4_and_broadcasts, DiscoveryService, LocalHostConfig, PeerDevice};
use protocol::{ControlMessage, MouseBtn, SERVICE_PORT};
use serde::{Deserialize, Serialize};
use server::{ActiveHostSessionInfo, HostServer};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, RwLock};
use tauri::{ipc::Response, AppHandle, Manager, State};
use uuid::Uuid;

struct AppState {
    host_cfg: Arc<RwLock<LocalHostConfig>>,
    discovery: Option<DiscoveryService>,
    host_server: HostServer,
    client: RemoteClientManager,
    is_secondary_instance: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedSettings {
    device_id: String,
    device_name: String,
    allow_remote: bool,
    pin: String,
    receive_dir: String,
    sync_clipboard: bool,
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
    };
    save_config(&cfg);
    cfg
}

fn save_config(cfg: &LocalHostConfig) {
    let persisted = PersistedSettings {
        device_id: cfg.device_id.clone(),
        device_name: cfg.device_name.clone(),
        allow_remote: cfg.allow_remote,
        pin: cfg.pin.clone(),
        receive_dir: cfg.receive_dir.clone(),
        sync_clipboard: cfg.sync_clipboard,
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
    }
}

#[tauri::command]
fn update_local_config(
    state: State<'_, AppState>,
    device_name: String,
    allow_remote: bool,
    pin: String,
    receive_dir: String,
    sync_clipboard: bool,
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

            app.manage(AppState {
                host_cfg,
                discovery,
                host_server,
                client: RemoteClientManager::new(),
                is_secondary_instance: is_secondary,
            });

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_local_status,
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
        ])
        .run(tauri::generate_context!())
        .expect("启动 LAN Desk 失败");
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
