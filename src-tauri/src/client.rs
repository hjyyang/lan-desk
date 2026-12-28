use crate::clipboard::ClipboardBridge;
use crate::discovery::{now_ms, LocalHostConfig};
use crate::protocol::{
    read_packet, write_control, write_packet, ControlMessage, MonitorDescriptor, SessionMode,
    WirePacket,
};
use crate::server::configure_tcp_stream;
use crate::transfer::{stream_files_to_peer, OutboundPacket};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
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
        configure_tcp_stream(&stream);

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

        // 启动 Ping 延迟测量与 FPS/码率统计协程
        let rtt_ms = Arc::new(AtomicU32::new(0));
        let frames_counter = Arc::new(AtomicU32::new(0));
        let bytes_counter = Arc::new(AtomicU32::new(0));
        let cur_width = Arc::new(AtomicU32::new(
            monitors.first().map(|m| m.width).unwrap_or(1920),
        ));
        let cur_height = Arc::new(AtomicU32::new(
            monitors.first().map(|m| m.height).unwrap_or(1080),
        ));

        let out_tx_ping = outbound_tx.clone();
        let stop_ping = stop_flag.clone();
        let rtt_stat = rtt_ms.clone();
        let fps_stat = frames_counter.clone();
        let bytes_stat = bytes_counter.clone();
        let w_stat = cur_width.clone();
        let h_stat = cur_height.clone();
        let app_stat = app.clone();

        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(1));
            loop {
                ticker.tick().await;
                if stop_ping.load(Ordering::Relaxed) {
                    break;
                }
                let _ = out_tx_ping
                    .send(OutboundPacket::Control(ControlMessage::Ping {
                        timestamp_ms: now_ms(),
                    }))
                    .await;

                let fps = fps_stat.swap(0, Ordering::Relaxed);
                let bytes = bytes_stat.swap(0, Ordering::Relaxed);
                let _ = app_stat.emit(
                    "remote-session-stats",
                    SessionStatsPayload {
                        rtt_ms: rtt_stat.load(Ordering::Relaxed),
                        fps,
                        kbps: (bytes * 8) / 1000,
                        width: w_stat.load(Ordering::Relaxed) as u16,
                        height: h_stat.load(Ordering::Relaxed) as u16,
                    },
                );
            }
        });

        // 启动 TCP 接收协程
        let stop_reader = stop_flag.clone();
        let active_holder = self.active.clone();
        let clip_reader = clip_bridge.clone();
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
        configure_tcp_stream(&stream);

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
