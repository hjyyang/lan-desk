use crate::clipboard::ClipboardBridge;
use crate::discovery::{now_ms, LocalHostConfig};
use crate::protocol::{
    read_packet, write_control, write_packet, ControlMessage, MonitorDescriptor, SessionMode,
    StreamConfig, WirePacket,
};
use crate::server::configure_tcp_stream;
use crate::transfer::{stream_files_to_peer, OutboundPacket};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConnectedPayload {
    pub target_ip: String,
    pub target_port: u16,
    pub host_name: String,
    pub monitors: Vec<MonitorDescriptor>,
    pub active_monitor: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatsPayload {
    pub rtt_ms: u32,
    pub fps: u32,
    pub kbps: u32,
    pub width: u16,
    pub height: u16,
}

#[derive(Clone)]
pub struct LatestClientFrame {
    pub seq: u32,
    pub width: u16,
    pub height: u16,
    pub cursor_x_norm: u16,
    pub cursor_y_norm: u16,
    pub cursor_shape: u8,
    pub jpeg: Arc<Vec<u8>>,
}

struct ActiveClientInner {
    outbound_tx: mpsc::Sender<OutboundPacket>,
    frame_rx: watch::Receiver<Option<LatestClientFrame>>,
    clip_bridge: ClipboardBridge,
    stop_flag: Arc<AtomicBool>,
    desired_stream_cfg: Arc<Mutex<(StreamConfig, bool, u64)>>,
}

/// 根据用户期望档位与当前拥塞降级等级 (0..=4) 计算实际下发给被控端的流参数：
/// - 等级 0：千兆有线 / 5G 满速环境，100% 保持用户所选原画与帧率；
/// - 等级 1..=4：当 2.4GHz 无线带宽打满导致内核排队 RTT 抬头时，阶梯压缩单帧体积与帧率迅速排空积压队列。
pub(crate) fn apply_congestion_tier(desired: StreamConfig, level: u8) -> StreamConfig {
    match level {
        0 => desired,
        1 => StreamConfig {
            fps: desired.fps.min(28),
            quality: desired.quality.min(64),
            scale_percent: desired.scale_percent.min(85),
        },
        2 => StreamConfig {
            fps: desired.fps.min(24),
            quality: desired.quality.min(54),
            scale_percent: desired.scale_percent.min(75),
        },
        3 => StreamConfig {
            fps: desired.fps.min(18),
            quality: desired.quality.min(46),
            scale_percent: desired.scale_percent.min(65),
        },
        _ => StreamConfig {
            fps: desired.fps.min(12),
            quality: desired.quality.min(38),
            scale_percent: desired.scale_percent.min(55),
        },
    }
}

pub struct RemoteClientManager {
    active: Arc<Mutex<Option<ActiveClientInner>>>,
}

impl RemoteClientManager {
    pub fn new() -> Self {
        Self {
            active: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn connect_remote(
        &self,
        app: AppHandle,
        host_cfg: Arc<RwLock<LocalHostConfig>>,
        target_ip: String,
        target_port: u16,
        pin: String,
    ) -> Result<SessionConnectedPayload, String> {
        // 如果已有旧连接，先清理断开
        self.disconnect().await;

        let addr = format!("{}:{target_port}", target_ip.trim());
        let stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| format!("连接 {addr} 超时，请检查 IP 地址与对方防火墙设置"))?
            .map_err(|e| format!("无法连接到 {addr}: {e}"))?;
        configure_tcp_stream(&stream, false);

        let (mut reader, mut writer) = stream.into_split();

        let (client_name, client_id, sync_clip_init) = {
            let cfg = host_cfg.read().unwrap();
            (
                cfg.device_name.clone(),
                cfg.device_id.clone(),
                cfg.sync_clipboard,
            )
        };

        write_control(
            &mut writer,
            &ControlMessage::AuthRequest {
                client_name,
                client_id,
                pin,
                mode: SessionMode::RemoteDesktop,
            },
        )
        .await?;

        let resp_pkt = tokio::time::timeout(Duration::from_secs(5), read_packet(&mut reader))
            .await
            .map_err(|_| "等待被控端鉴权响应超时".to_string())??;

        let (host_name, monitors) = match resp_pkt {
            WirePacket::Control(ControlMessage::AuthResponse {
                accepted,
                reason,
                host_name,
                monitors,
            }) => {
                if !accepted {
                    return Err(reason.unwrap_or_else(|| "对方拒绝了连接请求".into()));
                }
                (host_name, monitors)
            }
            _ => return Err("收到异常握手响应包".into()),
        };

        let (outbound_tx, mut outbound_rx) = mpsc::channel::<OutboundPacket>(256);
        let (frame_tx, frame_rx) = watch::channel::<Option<LatestClientFrame>>(None);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let clip_bridge = ClipboardBridge::new(sync_clip_init, true);

        // 启动剪贴板同步监听
        let (clip_tx, mut clip_rx) = mpsc::channel::<ControlMessage>(16);
        clip_bridge.spawn_watcher(clip_tx, stop_flag.clone());
        let out_tx_clip = outbound_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = clip_rx.recv().await {
                if out_tx_clip.send(OutboundPacket::Control(msg)).await.is_err() {
                    break;
                }
            }
        });

        // 启动 TCP 写入协程
        let stop_writer = stop_flag.clone();
        tokio::spawn(async move {
            while let Some(item) = outbound_rx.recv().await {
                if stop_writer.load(Ordering::Relaxed) {
                    break;
                }
                let res = match item {
                    OutboundPacket::Control(msg) => write_control(&mut writer, &msg).await,
                    OutboundPacket::Raw(kind, bytes) => {
                        write_packet(&mut writer, kind, &bytes).await
                    }
                };
                if res.is_err() {
                    break;
                }
            }
        });

        // 启动 250ms 级低延迟 Ping 测量、FPS/码率统计与弱网自适应防积压控流协程
        let rtt_ms = Arc::new(AtomicU32::new(0));
        let oldest_unacked_ping_ms = Arc::new(AtomicU64::new(0));
        let frames_counter = Arc::new(AtomicU32::new(0));
        let bytes_counter = Arc::new(AtomicU32::new(0));
        let cur_width = Arc::new(AtomicU32::new(
            monitors.first().map(|m| m.width).unwrap_or(1920),
        ));
        let cur_height = Arc::new(AtomicU32::new(
            monitors.first().map(|m| m.height).unwrap_or(1080),
        ));
        // 默认使用固定「均衡 30帧」(adaptive = false)，严格锁定用户选择的分辨率与画质，仅当用户主动切到「自动适应」时开启弱网动态降级
        let desired_stream_cfg = Arc::new(Mutex::new((
            StreamConfig {
                fps: 30,
                quality: 76,
                scale_percent: 100,
            },
            false,
            0u64,
        )));

        let out_tx_ping = outbound_tx.clone();
        let stop_ping = stop_flag.clone();
        let rtt_stat = rtt_ms.clone();
        let unacked_ping_stat = oldest_unacked_ping_ms.clone();
        let fps_stat = frames_counter.clone();
        let bytes_stat = bytes_counter.clone();
        let w_stat = cur_width.clone();
        let h_stat = cur_height.clone();
        let desired_for_gov = desired_stream_cfg.clone();
        let app_stat = app.clone();

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(250));
            let mut sub_tick: u64 = 0;
            let mut cur_level: u8 = 0;
            let mut floor_level: u8 = 0;
            let mut floor_hold_ticks: u32 = 0; // 250ms/tick
            let mut healthy_ticks: u32 = 0;
            let mut probe_up_guard_ticks: u32 = 0;
            let mut last_seen_epoch: u64 = 0;
            let mut last_sent_cfg = StreamConfig {
                fps: 30,
                quality: 76,
                scale_percent: 100,
            };

            loop {
                ticker.tick().await;
                if stop_ping.load(Ordering::Relaxed) {
                    break;
                }
                sub_tick = sub_tick.wrapping_add(1);

                // 每 500ms 发送一次 Ping 心跳测量端到端队列延迟
                if sub_tick % 2 == 1 {
                    let now = now_ms();
                    let _ = unacked_ping_stat.compare_exchange(
                        0,
                        now,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    );
                    let _ = out_tx_ping
                        .send(OutboundPacket::Control(ControlMessage::Ping {
                            timestamp_ms: now,
                        }))
                        .await;
                }

                // 同时结合在途未返回 Ping 的等待时长，无需等被视频队列堵住的 Pong 回来即可在 250ms 内提前感知积压
                let unacked = unacked_ping_stat.load(Ordering::SeqCst);
                let in_flight_ms = if unacked > 0 {
                    now_ms().saturating_sub(unacked) as u32
                } else {
                    0
                };
                let latest_pong_rtt = rtt_stat.load(Ordering::Relaxed);
                let effective_rtt = if in_flight_ms >= 90 {
                    latest_pong_rtt.max(in_flight_ms)
                } else {
                    latest_pong_rtt
                };

                // 每 1000ms 向前端推送一次平滑 FPS / RTT / 码率状态
                if sub_tick % 4 == 0 {
                    let fps = fps_stat.swap(0, Ordering::Relaxed);
                    let bytes = bytes_stat.swap(0, Ordering::Relaxed);
                    let _ = app_stat.emit(
                        "remote-session-stats",
                        SessionStatsPayload {
                            rtt_ms: effective_rtt,
                            fps,
                            kbps: (bytes * 8) / 1000,
                            width: w_stat.load(Ordering::Relaxed) as u16,
                            height: h_stat.load(Ordering::Relaxed) as u16,
                        },
                    );
                }

                // 读取用户当前所选档位：手动固定档位（高清原画 / 无线流畅 / 均衡 / 极速 / 超清）严格锁定 0 降级，绝不暗中变糊
                let (desired, adaptive_enabled, epoch) = *desired_for_gov.lock().unwrap();
                if epoch != last_seen_epoch {
                    last_seen_epoch = epoch;
                    cur_level = 0;
                    floor_level = 0;
                    floor_hold_ticks = 0;
                    healthy_ticks = 0;
                    probe_up_guard_ticks = 0;
                    last_sent_cfg = desired;
                }

                if !adaptive_enabled {
                    cur_level = 0;
                } else {
                    if probe_up_guard_ticks > 0 {
                        probe_up_guard_ticks -= 1;
                    }

                    if floor_level > 0 && effective_rtt <= 48 {
                        if floor_hold_ticks > 0 {
                            floor_hold_ticks -= 1;
                        } else {
                            floor_level -= 1;
                            floor_hold_ticks = 20;
                        }
                    }

                    if effective_rtt >= 240 {
                        if probe_up_guard_ticks > 0 {
                            floor_level = (cur_level + 1).min(3);
                            floor_hold_ticks = 40;
                            probe_up_guard_ticks = 0;
                        } else {
                            floor_level = floor_level.max(2);
                            floor_hold_ticks = floor_hold_ticks.max(24);
                        }
                        cur_level = 4;
                        healthy_ticks = 0;
                    } else if effective_rtt >= 140 {
                        if probe_up_guard_ticks > 0 {
                            floor_level = (cur_level + 1).min(3);
                            floor_hold_ticks = 40;
                            probe_up_guard_ticks = 0;
                            cur_level = floor_level;
                        } else {
                            cur_level = (cur_level + 2).min(4);
                            floor_level = floor_level.max(1);
                            floor_hold_ticks = floor_hold_ticks.max(20);
                        }
                        healthy_ticks = 0;
                    } else if effective_rtt >= 85 {
                        if probe_up_guard_ticks > 0 {
                            floor_level = (cur_level + 1).min(3);
                            floor_hold_ticks = 32;
                            probe_up_guard_ticks = 0;
                        }
                        cur_level = (cur_level + 1).min(3).max(floor_level);
                        healthy_ticks = 0;
                    } else if effective_rtt <= 45 && cur_level > floor_level {
                        healthy_ticks += 1;
                        if healthy_ticks >= 6 {
                            cur_level -= 1;
                            healthy_ticks = 0;
                            probe_up_guard_ticks = 10;
                        }
                    } else {
                        healthy_ticks = 0;
                    }
                }

                let target_cfg = apply_congestion_tier(desired, cur_level);
                if target_cfg.fps != last_sent_cfg.fps
                    || target_cfg.quality != last_sent_cfg.quality
                    || target_cfg.scale_percent != last_sent_cfg.scale_percent
                {
                    last_sent_cfg = target_cfg;
                    let _ = out_tx_ping
                        .send(OutboundPacket::Control(ControlMessage::SetStreamConfig {
                            fps: target_cfg.fps,
                            quality: target_cfg.quality,
                            scale_percent: target_cfg.scale_percent,
                        }))
                        .await;
                }
            }
        });

        // 启动 TCP 接收协程
        let stop_reader = stop_flag.clone();
        let active_holder = self.active.clone();
        let clip_reader = clip_bridge.clone();
        let unacked_for_reader = oldest_unacked_ping_ms;
        let app_reader = app.clone();

        tokio::spawn(async move {
            let mut disconnect_reason = "远控连接已断开".to_string();
            loop {
                if stop_reader.load(Ordering::Relaxed) {
                    break;
                }
                match read_packet(&mut reader).await {
                    Ok(WirePacket::Video(v)) => {
                        frames_counter.fetch_add(1, Ordering::Relaxed);
                        bytes_counter.fetch_add(v.jpeg.len() as u32, Ordering::Relaxed);
                        cur_width.store(v.width as u32, Ordering::Relaxed);
                        cur_height.store(v.height as u32, Ordering::Relaxed);

                        let _ = frame_tx.send(Some(LatestClientFrame {
                            seq: v.seq,
                            width: v.width,
                            height: v.height,
                            cursor_x_norm: v.cursor_x_norm,
                            cursor_y_norm: v.cursor_y_norm,
                            cursor_shape: v.cursor_shape,
                            jpeg: Arc::new(v.jpeg),
                        }));
                    }
                    Ok(WirePacket::Control(msg)) => match msg {
                        ControlMessage::Pong { timestamp_ms } => {
                            let diff = now_ms().saturating_sub(timestamp_ms) as u32;
                            rtt_ms.store(diff, Ordering::Relaxed);
                            let prev_unacked = unacked_for_reader.load(Ordering::SeqCst);
                            if prev_unacked > 0 && timestamp_ms >= prev_unacked {
                                let _ = unacked_for_reader.compare_exchange(
                                    prev_unacked,
                                    0,
                                    Ordering::SeqCst,
                                    Ordering::SeqCst,
                                );
                            }
                        }
                        ControlMessage::MonitorList {
                            monitors,
                            active_index,
                        } => {
                            let _ = app_reader.emit(
                                "remote-monitors-updated",
                                serde_json::json!({
                                    "monitors": monitors,
                                    "active_index": active_index
                                }),
                            );
                        }
                        ControlMessage::ClipboardText { text, content_hash } => {
                            clip_reader.apply_remote_text(text, content_hash);
                        }
                        ControlMessage::FileSavedAck {
                            file_name,
                            saved_path,
                            success,
                            error,
                            ..
                        } => {
                            let _ = app_reader.emit(
                                "remote-file-ack",
                                serde_json::json!({
                                    "file_name": file_name,
                                    "saved_path": saved_path,
                                    "success": success,
                                    "error": error
                                }),
                            );
                        }
                        ControlMessage::Disconnect { reason } => {
                            if let Some(r) = reason {
                                disconnect_reason = r;
                            }
                            break;
                        }
                        _ => {}
                    },
                    Ok(WirePacket::FileChunk(_)) => {}
                    Err(e) => {
                        if !e.contains("early eof") {
                            disconnect_reason = format!("远控连接已中断（{e}）");
                        }
                        break;
                    }
                }
            }

            let was_manual = stop_reader.swap(true, Ordering::SeqCst);
            *active_holder.lock().unwrap() = None;
            if !was_manual {
                let _ = app_reader.emit("remote-session-closed", disconnect_reason);
            }
        });

        *self.active.lock().unwrap() = Some(ActiveClientInner {
            outbound_tx,
            frame_rx,
            clip_bridge,
            stop_flag,
            desired_stream_cfg,
        });

        Ok(SessionConnectedPayload {
            target_ip,
            target_port,
            host_name,
            monitors,
            active_monitor: 0,
        })
    }

    pub async fn disconnect(&self) {
        let prev = self.active.lock().unwrap().take();
        if let Some(inner) = prev {
            inner.stop_flag.store(true, Ordering::SeqCst);
            let _ = inner
                .outbound_tx
                .send(OutboundPacket::Control(ControlMessage::Disconnect {
                    reason: None,
                }))
                .await;
        }
    }

    pub fn set_clipboard_sync(&self, enabled: bool) {
        if let Some(inner) = self.active.lock().unwrap().as_ref() {
            inner.clip_bridge.set_enabled(enabled);
        }
    }

    /// 立即将本机当前剪贴板文本推送给远端（用于窗口切回焦点时零延迟同步）
    pub fn push_local_clipboard_now(&self) {
        let pair = {
            let guard = self.active.lock().unwrap();
            guard
                .as_ref()
                .map(|i| (i.clip_bridge.clone(), i.outbound_tx.clone()))
        };
        if let Some((bridge, tx)) = pair {
            std::thread::spawn(move || {
                if let Some(msg) = bridge.read_current_for_push() {
                    let _ = tx.blocking_send(OutboundPacket::Control(msg));
                }
            });
        }
    }

    pub fn set_stream_config(
        &self,
        fps: u32,
        quality: u8,
        scale_percent: u8,
        adaptive: bool,
    ) -> Result<(), String> {
        let clamped = StreamConfig {
            fps: fps.clamp(5, 60),
            quality: quality.clamp(25, 95),
            scale_percent: scale_percent.clamp(35, 100),
        };
        {
            let guard = self.active.lock().unwrap();
            let inner = guard
                .as_ref()
                .ok_or_else(|| "当前没有活动的远控会话".to_string())?;
            let mut slot = inner.desired_stream_cfg.lock().unwrap();
            slot.0 = clamped;
            slot.1 = adaptive;
            slot.2 = slot.2.wrapping_add(1);
        }
        self.send_control_fast(ControlMessage::SetStreamConfig {
            fps: clamped.fps,
            quality: clamped.quality,
            scale_percent: clamped.scale_percent,
        })
    }

    pub fn send_control_fast(&self, msg: ControlMessage) -> Result<(), String> {
        let tx = {
            let guard = self.active.lock().unwrap();
            guard
                .as_ref()
                .map(|i| i.outbound_tx.clone())
                .ok_or_else(|| "当前没有活动的远控会话".to_string())?
        };
        // 对高频鼠标移动使用 try_send，避免通道满时阻塞前端线程
        match msg {
            ControlMessage::MouseMove { .. } => {
                let _ = tx.try_send(OutboundPacket::Control(msg));
                Ok(())
            }
            _ => {
                tauri::async_runtime::spawn(async move {
                    let _ = tx.send(OutboundPacket::Control(msg)).await;
                });
                Ok(())
            }
        }
    }

    /// 等待最新一帧视频并以零 JSON 序列化的二进制包返回给前端 Canvas
    /// (前 14 字节头: width u16, height u16, seq u32, cursor_x u16, cursor_y u16, cursor_shape u8, pad u8)
    pub async fn wait_next_frame(&self, last_seq: u32) -> Result<Vec<u8>, String> {
        fn pack_frame(f: &LatestClientFrame) -> Vec<u8> {
            let mut out = Vec::with_capacity(14 + f.jpeg.len());
            out.extend_from_slice(&f.width.to_be_bytes());
            out.extend_from_slice(&f.height.to_be_bytes());
            out.extend_from_slice(&f.seq.to_be_bytes());
            out.extend_from_slice(&f.cursor_x_norm.to_be_bytes());
            out.extend_from_slice(&f.cursor_y_norm.to_be_bytes());
            out.push(f.cursor_shape);
            out.push(0);
            out.extend_from_slice(&f.jpeg);
            out
        }

        let mut rx = {
            let guard = self.active.lock().unwrap();
            guard
                .as_ref()
                .map(|i| i.frame_rx.clone())
                .ok_or_else(|| "disconnected".to_string())?
        };

        // 如果当前已有比 last_seq 更新的帧，立即返回无需等待
        {
            let borrowed = rx.borrow_and_update();
            if let Some(f) = borrowed.as_ref() {
                if f.seq != last_seq {
                    return Ok(pack_frame(f));
                }
            }
        }

        // 否则等待新帧到达（超时 300ms 返回空字节供前端循环重检会话状态）
        match tokio::time::timeout(Duration::from_millis(300), rx.changed()).await {
            Ok(Ok(())) => {
                let borrowed = rx.borrow_and_update();
                if let Some(f) = borrowed.as_ref() {
                    return Ok(pack_frame(f));
                }
                Ok(Vec::new())
            }
            Ok(Err(_)) => Err("disconnected".into()),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// 在当前远控会话中发送文件
    pub async fn send_files_in_session(
        &self,
        app: AppHandle,
        paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        let tx = {
            let guard = self.active.lock().unwrap();
            guard
                .as_ref()
                .map(|i| i.outbound_tx.clone())
                .ok_or_else(|| "当前没有活动的远控连接".to_string())?
        };
        tokio::spawn(async move {
            let _ = stream_files_to_peer(paths, tx, app).await;
        });
        Ok(())
    }

    /// 从设备卡片直接一键发送文件（无需打开远控画面）
    pub async fn send_files_standalone(
        app: AppHandle,
        host_cfg: Arc<RwLock<LocalHostConfig>>,
        target_ip: String,
        target_port: u16,
        pin: String,
        paths: Vec<PathBuf>,
    ) -> Result<(), String> {
        let addr = format!("{}:{target_port}", target_ip.trim());
        let stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(&addr))
            .await
            .map_err(|_| format!("连接 {addr} 超时"))?
            .map_err(|e| format!("无法连接 {addr}: {e}"))?;
        configure_tcp_stream(&stream, false);

        let (mut reader, mut writer) = stream.into_split();
        let (client_name, client_id) = {
            let cfg = host_cfg.read().unwrap();
            (cfg.device_name.clone(), cfg.device_id.clone())
        };

        write_control(
            &mut writer,
            &ControlMessage::AuthRequest {
                client_name,
                client_id,
                pin,
                mode: SessionMode::FileOnly,
            },
        )
        .await?;

        let resp_pkt = tokio::time::timeout(Duration::from_secs(5), read_packet(&mut reader))
            .await
            .map_err(|_| "等待对方响应超时".to_string())??;

        match resp_pkt {
            WirePacket::Control(ControlMessage::AuthResponse {
                accepted, reason, ..
            }) => {
                if !accepted {
                    return Err(reason.unwrap_or_else(|| "对方拒绝了文件传输请求".into()));
                }
            }
            _ => return Err("握手响应异常".into()),
        }

        tokio::spawn(async move {
            let (tx, mut rx) = mpsc::channel::<OutboundPacket>(32);
            let app_ack = app.clone();

            let writer_task = tokio::spawn(async move {
                while let Some(item) = rx.recv().await {
                    let res = match item {
                        OutboundPacket::Control(msg) => write_control(&mut writer, &msg).await,
                        OutboundPacket::Raw(kind, bytes) => {
                            write_packet(&mut writer, kind, &bytes).await
                        }
                    };
                    if res.is_err() {
                        break;
                    }
                }
                let _ = write_control(&mut writer, &ControlMessage::Disconnect { reason: None }).await;
            });

            let reader_task = tokio::spawn(async move {
                while let Ok(WirePacket::Control(msg)) = read_packet(&mut reader).await {
                    if let ControlMessage::FileSavedAck {
                        file_name,
                        saved_path,
                        success,
                        error,
                        ..
                    } = msg
                    {
                        let _ = app_ack.emit(
                            "remote-file-ack",
                            serde_json::json!({
                                "file_name": file_name,
                                "saved_path": saved_path,
                                "success": success,
                                "error": error
                            }),
                        );
                    }
                }
            });

            let _ = stream_files_to_peer(paths, tx, app).await;
            // 留出短暂时间等待最后一个 FileSavedAck 返回后收尾
            tokio::time::sleep(Duration::from_millis(400)).await;
            let _ = writer_task.await;
            reader_task.abort();
        });

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_congestion_tiers_monotonic_and_preserve_level_zero() {
        let ultra = StreamConfig {
            fps: 60,
            quality: 90,
            scale_percent: 100,
        };
        let t0 = apply_congestion_tier(ultra, 0);
        assert_eq!(t0.fps, 60);
        assert_eq!(t0.quality, 90);
        assert_eq!(t0.scale_percent, 100);

        let mut prev = t0;
        for level in 1..=4 {
            let cur = apply_congestion_tier(ultra, level);
            assert!(cur.fps <= prev.fps);
            assert!(cur.quality < prev.quality);
            assert!(cur.scale_percent < prev.scale_percent);
            prev = cur;
        }

        // 用户若手动选择了更低码率的无线档位，轻度拥塞等级不应反向抬高用户所选参数
        let wifi = StreamConfig {
            fps: 24,
            quality: 54,
            scale_percent: 75,
        };
        let w1 = apply_congestion_tier(wifi, 1);
        assert_eq!(w1.fps, 24);
        assert_eq!(w1.quality, 54);
        assert_eq!(w1.scale_percent, 75);
    }
}
