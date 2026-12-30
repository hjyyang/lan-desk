use crate::capture::{enumerate_monitors, ScreenCapturer};
use crate::clipboard::ClipboardBridge;
use crate::discovery::LocalHostConfig;
use crate::input::{InjectOutcome, InputInjector};
use crate::protocol::{
    read_packet, write_control, write_packet, ControlMessage, MonitorDescriptor, PacketKind,
    SessionMode, StreamConfig, VideoFrameData, WirePacket, PROTOCOL_VERSION,
};
use crate::transfer::{IncomingFileReceiver, OutboundPacket};
use serde::{Deserialize, Serialize};
use socket2::{SockRef, TcpKeepalive};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

pub(crate) fn configure_tcp_stream(stream: &TcpStream, cap_send_buf: bool) {
    let _ = stream.set_nodelay(true);
    let sock = SockRef::from(stream);
    if cap_send_buf {
        // 限制被控端内核 TCP 发送缓冲区为 256KB（超过千兆局域网带宽时延积，不影响千兆满速吞吐，
        // 同时将 2.4GHz 窄带无线网卡上的内核旧帧积压上限从系统默认 1.5~2MB / 600ms 压制在 100ms 以内）
        let _ = sock.set_send_buffer_size(256 * 1024);
    }
    let ka = TcpKeepalive::new()
        .with_time(Duration::from_secs(5))
        .with_interval(Duration::from_secs(2));
    let _ = sock.set_tcp_keepalive(&ka);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveHostSessionInfo {
    pub session_id: String,
    pub client_name: String,
    pub client_ip: String,
    pub mode: SessionMode,
}

type SessionControlMap =
    HashMap<String, (ActiveHostSessionInfo, Arc<AtomicBool>, watch::Sender<bool>)>;

pub struct HostServer {
    active_sessions: Arc<Mutex<SessionControlMap>>,
    app: Option<AppHandle>,
}

impl HostServer {
    pub async fn start(
        app: Option<AppHandle>,
        host_cfg: Arc<RwLock<LocalHostConfig>>,
    ) -> Result<(Self, u16), String> {
        let base_port = host_cfg.read().unwrap().service_port;
        let mut bound_listener = None;
        let mut actual_port = base_port;

        for offset in 0..=10u16 {
            let try_port = base_port.saturating_add(offset);
            let bind_addr = format!("0.0.0.0:{try_port}");
            if let Ok(l) = TcpListener::bind(&bind_addr).await {
                bound_listener = Some(l);
                actual_port = try_port;
                break;
            }
        }

        let listener = bound_listener.ok_or_else(|| {
            format!(
                "无法绑定远控服务端口 ({base_port}~{})，请检查端口占用",
                base_port + 10
            )
        })?;

        let active_sessions: Arc<Mutex<SessionControlMap>> = Arc::new(Mutex::new(HashMap::new()));

        let sessions_clone = active_sessions.clone();
        let app_clone = app.clone();

        tokio::spawn(async move {
            loop {
                let (stream, peer_addr) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(e) => {
                        eprintln!("TCP accept 异常: {e}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                };
                configure_tcp_stream(&stream, true);

                let cfg = host_cfg.clone();
                let app_s = app_clone.clone();
                let sessions_s = sessions_clone.clone();

                tokio::spawn(async move {
                    handle_incoming_client(stream, peer_addr, cfg, app_s, sessions_s).await;
                });
            }
        });

        Ok((
            Self {
                active_sessions,
                app,
            },
            actual_port,
        ))
    }

    pub fn list_sessions(&self) -> Vec<ActiveHostSessionInfo> {
        let map = self.active_sessions.lock().unwrap();
        map.values().map(|(info, _, _)| info.clone()).collect()
    }

    pub fn kick_session(&self, session_id: &str) {
        let removed = {
            let mut map = self.active_sessions.lock().unwrap();
            map.remove(session_id)
        };
        if let Some((_, flag, kick_tx)) = removed {
            flag.store(true, Ordering::SeqCst);
            let _ = kick_tx.send(true);
        }
        let current = self.list_sessions();
        if let Some(a) = self.app.as_ref() {
            let _ = a.emit("host-sessions-updated", &current);
        }
    }
}

async fn handle_incoming_client(
    stream: TcpStream,
    peer_addr: SocketAddr,
    host_cfg: Arc<RwLock<LocalHostConfig>>,
    app: Option<AppHandle>,
    sessions: Arc<Mutex<SessionControlMap>>,
) {
    let (mut reader, mut writer) = stream.into_split();

    // 1. 等待鉴权握手包（5秒超时）
    let first_pkt = match tokio::time::timeout(Duration::from_secs(5), read_packet(&mut reader)).await
    {
        Ok(Ok(pkt)) => pkt,
        _ => return,
    };

    let (client_name, pin, mode, client_proto_ver) = match first_pkt {
        WirePacket::Control(ControlMessage::AuthRequest {
            client_name,
            pin,
            mode,
            proto_ver,
            ..
        }) => (client_name, pin, mode, proto_ver.unwrap_or(1)),
        _ => return,
    };

    let host_is_admin = crate::win_privilege::is_running_as_admin();

    let (allow_remote, expected_pin, host_name, sync_clip_init) = {
        let cfg = host_cfg.read().unwrap();
        (
            cfg.allow_remote,
            cfg.pin.trim().to_string(),
            cfg.device_name.clone(),
            cfg.sync_clipboard,
        )
    };

    if !allow_remote {
        let _ = write_control(
            &mut writer,
            &ControlMessage::AuthResponse {
                accepted: false,
                reason: Some("对方当前已关闭「允许被远控」开关".into()),
                host_name,
                monitors: vec![],
                proto_ver: Some(PROTOCOL_VERSION),
                host_is_admin: Some(host_is_admin),
            },
        )
        .await;
        return;
    }

    if !expected_pin.is_empty() && pin.trim() != expected_pin {
        let _ = write_control(
            &mut writer,
            &ControlMessage::AuthResponse {
                accepted: false,
                reason: Some("访问验证码错误，请核对后重试".into()),
                host_name,
                monitors: vec![],
                proto_ver: Some(PROTOCOL_VERSION),
                host_is_admin: Some(host_is_admin),
            },
        )
        .await;
        return;
    }

    let monitors = enumerate_monitors();
    if mode == SessionMode::RemoteDesktop && monitors.is_empty() {
        let _ = write_control(
            &mut writer,
            &ControlMessage::AuthResponse {
                accepted: false,
                reason: Some("被控端未检测到可用显示器".into()),
                host_name,
                monitors: vec![],
                proto_ver: Some(PROTOCOL_VERSION),
                host_is_admin: Some(host_is_admin),
            },
        )
        .await;
        return;
    }

    if write_control(
        &mut writer,
        &ControlMessage::AuthResponse {
            accepted: true,
            reason: None,
            host_name,
            monitors: monitors.clone(),
            proto_ver: Some(PROTOCOL_VERSION),
            host_is_admin: Some(host_is_admin),
        },
    )
    .await
    .is_err()
    {
        return;
    }

    // 注册在线会话
    let session_id = Uuid::new_v4().to_string();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let (kick_tx, kick_rx) = watch::channel(false);
    let info = ActiveHostSessionInfo {
        session_id: session_id.clone(),
        client_name,
        client_ip: peer_addr.ip().to_string(),
        mode,
    };

    {
        let mut map = sessions.lock().unwrap();
        map.insert(session_id.clone(), (info, stop_flag.clone(), kick_tx));
        let list: Vec<ActiveHostSessionInfo> = map.values().map(|(i, _, _)| i.clone()).collect();
        if let Some(a) = app.as_ref() {
            let _ = a.emit("host-sessions-updated", &list);
        }
    }

    let (ctrl_tx, mut ctrl_rx) = mpsc::channel::<OutboundPacket>(128);
    let (video_tx, mut video_rx) = watch::channel::<Option<Vec<u8>>>(None);

    // 共享给采集线程与输入注入器的当前活动显示器索引、安全桌面状态和流参数
    let active_mon_idx = Arc::new(AtomicUsize::new(0));
    let in_secure_desktop_flag = Arc::new(AtomicBool::new(false));
    let stream_cfg = Arc::new(RwLock::new(StreamConfig::default()));
    let monitors_shared = Arc::new(RwLock::new(monitors));

    // 如果是远控桌面模式，启动独立抓屏编码线程 + 剪贴板同步
    let clip_bridge = ClipboardBridge::new(sync_clip_init, false);
    if mode == SessionMode::RemoteDesktop {
        let (clip_tx, mut clip_rx) = mpsc::channel::<ControlMessage>(16);
        clip_bridge.spawn_watcher(clip_tx, stop_flag.clone());
        let ctrl_tx_clip = ctrl_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = clip_rx.recv().await {
                if ctrl_tx_clip.send(OutboundPacket::Control(msg)).await.is_err() {
                    break;
                }
            }
        });

        let stop_cap = stop_flag.clone();
        let mon_idx_cap = active_mon_idx.clone();
        let cfg_cap = stream_cfg.clone();
        let mons_cap = monitors_shared.clone();
        let ctrl_tx_cap = ctrl_tx.clone();
        let secure_flag_cap = in_secure_desktop_flag.clone();

        let mut current_scfg = *cfg_cap.read().unwrap();

        std::thread::spawn(move || {
            let mut current_idx = 0usize;
            let initial_mon = {
                let list = mons_cap.read().unwrap();
                list.first().cloned()
            };
            let Some(first_mon) = initial_mon else {
                return;
            };
            let mut capturer = ScreenCapturer::new(first_mon);
            let mut seq: u32 = 0;
            let mut was_secure = false;

            while !stop_cap.load(Ordering::Relaxed) {
                let tick_start = Instant::now();
                let desired_idx = mon_idx_cap.load(Ordering::Relaxed);
                if desired_idx != current_idx {
                    let next_mon: Option<MonitorDescriptor> = {
                        let list = mons_cap.read().unwrap();
                        list.get(desired_idx).cloned()
                    };
                    if let Some(m) = next_mon {
                        current_idx = desired_idx;
                        capturer = ScreenCapturer::new(m);
                    }
                }

                let scfg = *cfg_cap.read().unwrap();
                if scfg.quality != current_scfg.quality
                    || scfg.scale_percent != current_scfg.scale_percent
                {
                    current_scfg = scfg;
                    capturer.reset_dedup();
                }
                let fps = scfg.fps.clamp(5, 60);
                let frame_interval = Duration::from_micros(1_000_000 / fps as u64);

                let cap_res = capturer.capture_and_encode(scfg.quality, scfg.scale_percent, fps * 2);
                let now_secure = capturer.is_in_secure_desktop();
                if now_secure != was_secure {
                    was_secure = now_secure;
                    secure_flag_cap.store(now_secure, Ordering::SeqCst);
                    if client_proto_ver >= 2 {
                        let status_msg = if now_secure {
                            ControlMessage::HostStatus {
                                code: "secure_desktop".into(),
                                message: "远端正处于 Windows UAC 权限确认弹窗或锁屏安全桌面，需在被控电脑完成确认或解锁后继续操作".into(),
                                can_elevate: false,
                            }
                        } else {
                            ControlMessage::HostStatus {
                                code: "ok".into(),
                                message: String::new(),
                                can_elevate: false,
                            }
                        };
                        let _ = ctrl_tx_cap.try_send(OutboundPacket::Control(status_msg));
                    }
                }

                match cap_res {
                    Ok(Some(res)) => {
                        seq = seq.wrapping_add(1);
                        let pkt = VideoFrameData {
                            seq,
                            monitor_index: current_idx as u16,
                            width: res.width,
                            height: res.height,
                            cursor_x_norm: res.cursor_x_norm,
                            cursor_y_norm: res.cursor_y_norm,
                            cursor_shape: res.cursor_shape,
                            jpeg: res.jpeg,
                        };
                        if video_tx.send(Some(pkt.encode())).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }

                let elapsed = tick_start.elapsed();
                if elapsed < frame_interval {
                    std::thread::sleep(frame_interval - elapsed);
                }
            }
        });
    }

    // 启动发送循环（控制消息/文件块高优先级，视频帧取最新一帧零堆积）
    let stop_writer = stop_flag.clone();
    let mut kick_rx_writer = kick_rx.clone();
    let writer_handle = tokio::spawn(async move {
        loop {
            if *kick_rx_writer.borrow() || stop_writer.load(Ordering::Relaxed) {
                let _ = write_control(
                    &mut writer,
                    &ControlMessage::Disconnect {
                        reason: Some("被控端主动断开了连接".into()),
                    },
                )
                .await;
                break;
            }

            tokio::select! {
                biased;
                _ = kick_rx_writer.changed() => {
                    if *kick_rx_writer.borrow() {
                        let _ = write_control(
                            &mut writer,
                            &ControlMessage::Disconnect {
                                reason: Some("被控端主动断开了连接".into()),
                            },
                        )
                        .await;
                        break;
                    }
                }
                maybe_pkt = ctrl_rx.recv() => {
                    match maybe_pkt {
                        Some(OutboundPacket::Control(msg)) => {
                            if write_control(&mut writer, &msg).await.is_err() {
                                break;
                            }
                        }
                        Some(OutboundPacket::Raw(kind, bytes)) => {
                            if write_packet(&mut writer, kind, &bytes).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                res = video_rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                    let latest = video_rx.borrow_and_update().clone();
                    if let Some(frame_bytes) = latest {
                        if write_packet(&mut writer, PacketKind::VideoFrame, &frame_bytes).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    // 接收与处理控制端指令及文件块
    // 注意：严禁使用短周期轮询 timeout + continue 包裹非取消安全的 read_packet；
    // 此处仅设置单次死亡判定上限（18s 完全无心跳包直接 break 回收僵尸会话），绝不跨超时边界重试读取。
    let mut injector = InputInjector::new();
    let mut file_receiver = IncomingFileReceiver::new(app.clone());
    let mut kick_rx_reader = kick_rx;
    let mut reported_input_block: Option<&'static str> = None;
    let mut last_block_notify_at = Instant::now();
    let idle_limit = if mode == SessionMode::RemoteDesktop {
        Duration::from_secs(18)
    } else {
        Duration::from_secs(60)
    };

    loop {
        if *kick_rx_reader.borrow() || stop_flag.load(Ordering::Relaxed) {
            break;
        }

        let pkt = tokio::select! {
            biased;
            _ = kick_rx_reader.changed() => {
                break;
            }
            res = tokio::time::timeout(idle_limit, read_packet(&mut reader)) => {
                match res {
                    Ok(Ok(p)) => p,
                    _ => break,
                }
            }
        };

        // 实时同步被控端剪贴板开关配置
        clip_bridge.set_enabled(host_cfg.read().unwrap().sync_clipboard);
        let mut did_input_action = false;

        match pkt {
            WirePacket::Control(msg) => match msg {
                ControlMessage::Ping { timestamp_ms } => {
                    let _ = ctrl_tx
                        .send(OutboundPacket::Control(ControlMessage::Pong {
                            timestamp_ms,
                        }))
                        .await;
                }
                ControlMessage::SelectMonitor { index } => {
                    let fresh = enumerate_monitors();
                    let clamped = index.min(fresh.len().saturating_sub(1));
                    *monitors_shared.write().unwrap() = fresh.clone();
                    active_mon_idx.store(clamped, Ordering::SeqCst);
                    let _ = ctrl_tx
                        .send(OutboundPacket::Control(ControlMessage::MonitorList {
                            monitors: fresh,
                            active_index: clamped,
                        }))
                        .await;
                }
                ControlMessage::SetStreamConfig {
                    fps,
                    quality,
                    scale_percent,
                } => {
                    let mut cfg = stream_cfg.write().unwrap();
                    cfg.fps = fps.clamp(5, 60);
                    cfg.quality = quality.clamp(25, 95);
                    cfg.scale_percent = scale_percent.clamp(35, 100);
                }
                ControlMessage::MouseMove { x_norm, y_norm } => {
                    if mode == SessionMode::RemoteDesktop {
                        let cur_mon = {
                            let idx = active_mon_idx.load(Ordering::Relaxed);
                            let list = monitors_shared.read().unwrap();
                            list.get(idx).or_else(|| list.first()).cloned()
                        };
                        if let Some(m) = cur_mon {
                            injector.move_mouse(&m, x_norm, y_norm);
                            did_input_action = true;
                        }
                    }
                }
                ControlMessage::MouseButton {
                    button,
                    down,
                    x_norm,
                    y_norm,
                } => {
                    if mode == SessionMode::RemoteDesktop {
                        let cur_mon = {
                            let idx = active_mon_idx.load(Ordering::Relaxed);
                            let list = monitors_shared.read().unwrap();
                            list.get(idx).or_else(|| list.first()).cloned()
                        };
                        if let Some(m) = cur_mon {
                            injector.mouse_button(&m, button, down, x_norm, y_norm);
                            did_input_action = true;
                        }
                    }
                }
                ControlMessage::MouseWheel { delta_x, delta_y } => {
                    if mode == SessionMode::RemoteDesktop {
                        injector.mouse_wheel(delta_x, delta_y);
                        did_input_action = true;
                    }
                }
                ControlMessage::KeyEvent { code, down } => {
                    if mode == SessionMode::RemoteDesktop {
                        injector.key_event(&code, down);
                        did_input_action = true;
                    }
                }
                ControlMessage::SpecialKeyCombo { combo } => {
                    if mode == SessionMode::RemoteDesktop {
                        injector.special_combo(&combo);
                        did_input_action = true;
                    }
                }
                ControlMessage::RequestHostElevate => {
                    if client_proto_ver >= 2 && !crate::win_privilege::is_running_as_admin() {
                        match crate::win_privilege::spawn_elevated_self(true) {
                            Ok(()) => {
                                let _ = ctrl_tx
                                    .send(OutboundPacket::Control(ControlMessage::HostStatus {
                                        code: "elevating".into(),
                                        message: "被控端已获管理员授权，正在无缝重启远控服务...".into(),
                                        can_elevate: false,
                                    }))
                                    .await;
                                tokio::time::sleep(Duration::from_millis(80)).await;
                                crate::trigger_silent_exit_for_relaunch(app.clone());
                                break;
                            }
                            Err(e) => {
                                let _ = ctrl_tx
                                    .send(OutboundPacket::Control(ControlMessage::HostStatus {
                                        code: "uipi_blocked".into(),
                                        message: format!("被控端未完成管理员提权确认（{e}），请在被控电脑同意 UAC 授权或手动以管理员身份运行"),
                                        can_elevate: true,
                                    }))
                                    .await;
                            }
                        }
                    }
                }
                ControlMessage::ClipboardText { text, content_hash } => {
                    clip_bridge.apply_remote_text(text, content_hash);
                }
                ControlMessage::FileStart {
                    transfer_id,
                    file_name,
                    total_bytes,
                } => {
                    let recv_dir = host_cfg.read().unwrap().receive_dir.clone();
                    if let Some(err_ack) = file_receiver
                        .handle_start(&recv_dir, transfer_id, file_name, total_bytes)
                        .await
                    {
                        let _ = ctrl_tx.send(OutboundPacket::Control(err_ack)).await;
                    }
                }
                ControlMessage::FileComplete { transfer_id } => {
                    if let Some(ack) = file_receiver.handle_complete(transfer_id).await {
                        let _ = ctrl_tx.send(OutboundPacket::Control(ack)).await;
                    }
                }
                ControlMessage::Disconnect { .. } => break,
                _ => {}
            },
            WirePacket::FileChunk(chunk) => {
                file_receiver.handle_chunk(chunk).await;
            }
            WirePacket::Video(_) => {}
        }

        if did_input_action
            && client_proto_ver >= 2
            && !in_secure_desktop_flag.load(Ordering::Relaxed)
        {
            match injector.last_outcome() {
                InjectOutcome::BlockedByUipi => {
                    if reported_input_block != Some("uipi_blocked")
                        || last_block_notify_at.elapsed() >= Duration::from_secs(3)
                    {
                        reported_input_block = Some("uipi_blocked");
                        last_block_notify_at = Instant::now();
                        let _ = ctrl_tx.try_send(OutboundPacket::Control(
                            ControlMessage::HostStatus {
                                code: "uipi_blocked".into(),
                                message: "远端当前窗口具有管理员权限（如组策略 / 任务管理器 / 安装程序），但被控端未以管理员身份运行，键鼠已被 Windows 安全策略拦截".into(),
                                can_elevate: cfg!(target_os = "windows")
                                    && !crate::win_privilege::is_running_as_admin(),
                            },
                        ));
                    }
                }
                InjectOutcome::BlockedBySecureDesktop => {
                    if reported_input_block != Some("secure_desktop")
                        || last_block_notify_at.elapsed() >= Duration::from_secs(3)
                    {
                        reported_input_block = Some("secure_desktop");
                        last_block_notify_at = Instant::now();
                        let _ = ctrl_tx.try_send(OutboundPacket::Control(
                            ControlMessage::HostStatus {
                                code: "secure_desktop".into(),
                                message: "远端正处于 Windows UAC 权限确认弹窗或锁屏安全桌面，需在被控电脑完成确认或解锁".into(),
                                can_elevate: false,
                            },
                        ));
                    }
                }
                InjectOutcome::Ok => {
                    if reported_input_block.is_some() {
                        reported_input_block = None;
                        let _ = ctrl_tx.try_send(OutboundPacket::Control(
                            ControlMessage::HostStatus {
                                code: "ok".into(),
                                message: String::new(),
                                can_elevate: false,
                            },
                        ));
                    }
                }
            }
        }
    }

    stop_flag.store(true, Ordering::SeqCst);
    injector.release_all();
    writer_handle.abort();

    {
        let mut map = sessions.lock().unwrap();
        map.remove(&session_id);
        let list: Vec<ActiveHostSessionInfo> = map.values().map(|(i, _, _)| i.clone()).collect();
        if let Some(a) = app.as_ref() {
            let _ = a.emit("host-sessions-updated", &list);
        }
    }
}
