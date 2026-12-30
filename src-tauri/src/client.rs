use crate::clipboard::ClipboardBridge;
use crate::discovery::{now_ms, LocalHostConfig};
use crate::protocol::{
    read_packet, write_control, write_packet, ControlMessage, MonitorDescriptor, SessionMode,
    StreamConfig, WirePacket, PROTOCOL_VERSION,
};
use crate::server::configure_tcp_stream;
use crate::transfer::{stream_files_to_peer, OutboundPacket};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::net::{
    tcp::{OwnedReadHalf, OwnedWriteHalf},
    TcpStream,
};
use tokio::sync::{mpsc, watch, Notify};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConnectedPayload {
    pub target_ip: String,
    pub target_port: u16,
    pub host_name: String,
    pub monitors: Vec<MonitorDescriptor>,
    pub active_monitor: usize,
    #[serde(default = "default_true")]
    pub host_is_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStatsPayload {
    pub rtt_ms: u32,
    pub fps: u32,
    pub kbps: u32,
    pub width: u16,
    pub height: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteHostStatusPayload {
    pub code: String,
    pub message: String,
    pub can_elevate: bool,
    pub host_is_admin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteLinkStatePayload {
    pub state: String, // "ok" | "stalled" | "reconnecting"
    pub message: String,
    pub attempt: u32,
    pub max_attempts: u32,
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
    outbound_tx: Arc<Mutex<mpsc::Sender<OutboundPacket>>>,
    frame_rx: watch::Receiver<Option<LatestClientFrame>>,
    clip_bridge: ClipboardBridge,
    stop_flag: Arc<AtomicBool>,
    reconnect_notify: Arc<Notify>,
    elevate_grace_until_ms: Arc<AtomicU64>,
    active_monitor: Arc<AtomicUsize>,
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

struct HandshakeSuccess {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    host_name: String,
    monitors: Vec<MonitorDescriptor>,
    host_proto_ver: u32,
    host_is_admin: bool,
}

enum HandshakeFailure {
    Rejected(String),
    Transport(String),
}

async fn dial_and_authenticate(
    host_cfg: &Arc<RwLock<LocalHostConfig>>,
    target_ip: &str,
    target_port: u16,
    pin: &str,
    connect_timeout: Duration,
) -> Result<HandshakeSuccess, HandshakeFailure> {
    let addr = format!("{}:{target_port}", target_ip.trim());
    let stream = tokio::time::timeout(connect_timeout, TcpStream::connect(&addr))
        .await
        .map_err(|_| {
            HandshakeFailure::Transport(format!(
                "连接 {addr} 超时，请检查 IP 地址与对方防火墙设置"
            ))
        })?
        .map_err(|e| HandshakeFailure::Transport(format!("无法连接到 {addr}: {e}")))?;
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
            pin: pin.to_string(),
            mode: SessionMode::RemoteDesktop,
            proto_ver: Some(PROTOCOL_VERSION),
        },
    )
    .await
    .map_err(HandshakeFailure::Transport)?;

    let resp_pkt = tokio::time::timeout(connect_timeout, read_packet(&mut reader))
        .await
        .map_err(|_| HandshakeFailure::Transport("等待被控端鉴权响应超时".to_string()))?
        .map_err(HandshakeFailure::Transport)?;

    match resp_pkt {
        WirePacket::Control(ControlMessage::AuthResponse {
            accepted,
            reason,
            host_name,
            monitors,
            proto_ver,
            host_is_admin,
        }) => {
            if !accepted {
                return Err(HandshakeFailure::Rejected(
                    reason.unwrap_or_else(|| "对方拒绝了连接请求".into()),
                ));
            }
            Ok(HandshakeSuccess {
                reader,
                writer,
                host_name,
                monitors,
                host_proto_ver: proto_ver.unwrap_or(1),
                host_is_admin: host_is_admin.unwrap_or(true),
            })
        }
        _ => Err(HandshakeFailure::Transport("收到异常握手响应包".into())),
    }
}

enum ConnExitKind {
    ManualStop,
    PeerRejectedOrKicked(String),
    NeedReconnect(String),
}

async fn run_single_tcp_generation(
    mut reader: OwnedReadHalf,
    mut writer: OwnedWriteHalf,
    mut outbound_rx: mpsc::Receiver<OutboundPacket>,
    outbound_tx: mpsc::Sender<OutboundPacket>,
    frame_tx: watch::Sender<Option<LatestClientFrame>>,
    clip_bridge: ClipboardBridge,
    session_stop: Arc<AtomicBool>,
    reconnect_notify: Arc<Notify>,
    desired_stream_cfg: Arc<Mutex<(StreamConfig, bool, u64)>>,
    initial_monitors: &[MonitorDescriptor],
    host_is_admin: bool,
    seq_base: &AtomicU32,
    app: AppHandle,
) -> ConnExitKind {
    let conn_closed = Arc::new(AtomicBool::new(false));
    let stall_abort_notify = Arc::new(Notify::new());

    // 1. 启动 TCP 写入协程
    let stop_writer = session_stop.clone();
    let closed_writer = conn_closed.clone();
    let writer_handle = tokio::spawn(async move {
        while let Some(item) = outbound_rx.recv().await {
            if stop_writer.load(Ordering::Relaxed) || closed_writer.load(Ordering::Relaxed) {
                break;
            }
            let res = match item {
                OutboundPacket::Control(msg) => write_control(&mut writer, &msg).await,
                OutboundPacket::Raw(kind, bytes) => write_packet(&mut writer, kind, &bytes).await,
            };
            if res.is_err() {
                break;
            }
        }
    });

    // 2. 启动 250ms 级低延迟 Ping 测量、静默死连接侦测、FPS/码率统计与弱网自适应控流协程
    let rtt_ms = Arc::new(AtomicU32::new(0));
    let oldest_unacked_ping_ms = Arc::new(AtomicU64::new(0));
    let last_rx_ms = Arc::new(AtomicU64::new(now_ms()));
    let frames_counter = Arc::new(AtomicU32::new(0));
    let bytes_counter = Arc::new(AtomicU32::new(0));
    let cur_width = Arc::new(AtomicU32::new(
        initial_monitors.first().map(|m| m.width).unwrap_or(1920),
    ));
    let cur_height = Arc::new(AtomicU32::new(
        initial_monitors.first().map(|m| m.height).unwrap_or(1080),
    ));

    let out_tx_ping = outbound_tx.clone();
    let stop_ping = session_stop.clone();
    let closed_ping = conn_closed.clone();
    let stall_abort_ping = stall_abort_notify.clone();
    let rtt_stat = rtt_ms.clone();
    let unacked_ping_stat = oldest_unacked_ping_ms.clone();
    let last_rx_stat = last_rx_ms.clone();
    let fps_stat = frames_counter.clone();
    let bytes_stat = bytes_counter.clone();
    let w_stat = cur_width.clone();
    let h_stat = cur_height.clone();
    let desired_for_gov = desired_stream_cfg.clone();
    let app_stat = app.clone();

    let gov_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        let mut sub_tick: u64 = 0;
        let mut cur_level: u8 = 0;
        let mut floor_level: u8 = 0;
        let mut floor_hold_ticks: u32 = 0;
        let mut healthy_ticks: u32 = 0;
        let mut probe_up_guard_ticks: u32 = 0;
        let mut last_seen_epoch: u64 = 0;
        let mut reported_stalled = false;
        let mut last_sent_cfg = StreamConfig {
            fps: 30,
            quality: 76,
            scale_percent: 100,
        };

        loop {
            ticker.tick().await;
            if stop_ping.load(Ordering::Relaxed) || closed_ping.load(Ordering::Relaxed) {
                break;
            }
            sub_tick = sub_tick.wrapping_add(1);

            let now = now_ms();
            if sub_tick % 2 == 1 {
                let _ = unacked_ping_stat.compare_exchange(
                    0,
                    now,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
                let _ = out_tx_ping
                    .try_send(OutboundPacket::Control(ControlMessage::Ping {
                        timestamp_ms: now,
                    }));
            }

            let unacked = unacked_ping_stat.load(Ordering::SeqCst);
            let in_flight_ms = if unacked > 0 {
                now.saturating_sub(unacked) as u32
            } else {
                0
            };
            let silence_ms = now.saturating_sub(last_rx_stat.load(Ordering::Relaxed));

            // 静默半开死连接侦测：当 Ping 未收到确认且整条 TCP 接收流完全静默 >= 2.2s 时提示用户；
            // 静默 >= 5.5s 时立即判定底层 TCP 假死（如 Wi-Fi 漫游或虚拟网卡切换），主动切断并无缝重连！
            if unacked > 0 && silence_ms >= 5500 {
                stall_abort_ping.notify_one();
                break;
            } else if unacked > 0 && silence_ms >= 2200 {
                if !reported_stalled {
                    reported_stalled = true;
                    let _ = app_stat.emit(
                        "remote-link-state",
                        RemoteLinkStatePayload {
                            state: "stalled".into(),
                            message: "网络链路响应延迟，正在检测并自动恢复连接...".into(),
                            attempt: 0,
                            max_attempts: 0,
                        },
                    );
                }
            } else if reported_stalled && silence_ms < 1000 {
                reported_stalled = false;
                let _ = app_stat.emit(
                    "remote-link-state",
                    RemoteLinkStatePayload {
                        state: "ok".into(),
                        message: String::new(),
                        attempt: 0,
                        max_attempts: 0,
                    },
                );
            }

            let latest_pong_rtt = rtt_stat.load(Ordering::Relaxed);
            let effective_rtt = if in_flight_ms >= 90 {
                latest_pong_rtt.max(in_flight_ms)
            } else {
                latest_pong_rtt
            };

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

    // 3. TCP 读取主循环（支持假死看门狗唤醒与用户手动立即重连信号）
    let mut max_seen_seq = seq_base.load(Ordering::Relaxed);
    let base_offset = max_seen_seq;

    let exit_kind = loop {
        if session_stop.load(Ordering::Relaxed) {
            break ConnExitKind::ManualStop;
        }

        let pkt_res = tokio::select! {
            biased;
            _ = stall_abort_notify.notified() => {
                break ConnExitKind::NeedReconnect("网络链路长时间无响应，正在重连".into());
            }
            _ = reconnect_notify.notified() => {
                if session_stop.load(Ordering::Relaxed) {
                    break ConnExitKind::ManualStop;
                }
                break ConnExitKind::NeedReconnect("正在重新建立远控连接".into());
            }
            res = read_packet(&mut reader) => res,
        };

        last_rx_ms.store(now_ms(), Ordering::Relaxed);

        match pkt_res {
            Ok(WirePacket::Video(v)) => {
                frames_counter.fetch_add(1, Ordering::Relaxed);
                bytes_counter.fetch_add(v.jpeg.len() as u32, Ordering::Relaxed);
                cur_width.store(v.width as u32, Ordering::Relaxed);
                cur_height.store(v.height as u32, Ordering::Relaxed);

                let global_seq = base_offset.wrapping_add(v.seq).max(1);
                max_seen_seq = global_seq;

                let _ = frame_tx.send(Some(LatestClientFrame {
                    seq: global_seq,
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
                    let prev_unacked = oldest_unacked_ping_ms.load(Ordering::SeqCst);
                    if prev_unacked > 0 && timestamp_ms >= prev_unacked {
                        let _ = oldest_unacked_ping_ms.compare_exchange(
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
                    let _ = app.emit(
                        "remote-monitors-updated",
                        serde_json::json!({
                            "monitors": monitors,
                            "active_index": active_index
                        }),
                    );
                }
                ControlMessage::HostStatus {
                    code,
                    message,
                    can_elevate,
                } => {
                    let _ = app.emit(
                        "remote-host-status",
                        RemoteHostStatusPayload {
                            code,
                            message,
                            can_elevate,
                            host_is_admin,
                        },
                    );
                }
                ControlMessage::ClipboardText { text, content_hash } => {
                    clip_bridge.apply_remote_text(text, content_hash);
                }
                ControlMessage::FileSavedAck {
                    file_name,
                    saved_path,
                    success,
                    error,
                    ..
                } => {
                    let _ = app.emit(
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
                    let text = reason.unwrap_or_else(|| "远控连接已断开".into());
                    break ConnExitKind::PeerRejectedOrKicked(text);
                }
                _ => {}
            },
            Ok(WirePacket::FileChunk(_)) => {}
            Err(e) => {
                if session_stop.load(Ordering::Relaxed) {
                    break ConnExitKind::ManualStop;
                }
                let reason = if e.contains("early eof") {
                    "远控连接已中断".to_string()
                } else {
                    format!("远控连接已中断（{e}）")
                };
                break ConnExitKind::NeedReconnect(reason);
            }
        }
    };

    seq_base.store(max_seen_seq.wrapping_add(1), Ordering::Relaxed);
    conn_closed.store(true, Ordering::SeqCst);
    writer_handle.abort();
    gov_handle.abort();
    exit_kind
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

        let first = dial_and_authenticate(
            &host_cfg,
            &target_ip,
            target_port,
            &pin,
            Duration::from_secs(5),
        )
        .await
        .map_err(|e| match e {
            HandshakeFailure::Rejected(msg) | HandshakeFailure::Transport(msg) => msg,
        })?;

        let _ = first.host_proto_ver;
        let initial_host_name = first.host_name.clone();
        let initial_monitors = first.monitors.clone();
        let initial_host_is_admin = first.host_is_admin;

        let sync_clip_init = host_cfg.read().unwrap().sync_clipboard;
        let (outbound_tx_init, outbound_rx_init) = mpsc::channel::<OutboundPacket>(256);
        let shared_outbound_tx = Arc::new(Mutex::new(outbound_tx_init.clone()));
        let (frame_tx, frame_rx) = watch::channel::<Option<LatestClientFrame>>(None);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let reconnect_notify = Arc::new(Notify::new());
        let elevate_grace_until_ms = Arc::new(AtomicU64::new(0));
        let active_monitor = Arc::new(AtomicUsize::new(0));
        let clip_bridge = ClipboardBridge::new(sync_clip_init, true);

        // 默认使用固定「均衡 30帧」(adaptive = false)，严格锁定用户选择的分辨率与画质
        let desired_stream_cfg = Arc::new(Mutex::new((
            StreamConfig {
                fps: 30,
                quality: 76,
                scale_percent: 100,
            },
            false,
            0u64,
        )));

        // 启动持久剪贴板同步监听（自动投递至当前最新一代 TCP 发送通道）
        let (clip_tx, mut clip_rx) = mpsc::channel::<ControlMessage>(16);
        clip_bridge.spawn_watcher(clip_tx, stop_flag.clone());
        let shared_tx_clip = shared_outbound_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = clip_rx.recv().await {
                let cur_tx = shared_tx_clip.lock().unwrap().clone();
                let _ = cur_tx.send(OutboundPacket::Control(msg)).await;
            }
        });

        // 启动会话级连接守护与无缝自动重连协程
        let active_holder = self.active.clone();
        let stop_sup = stop_flag.clone();
        let reconn_sup = reconnect_notify.clone();
        let elevate_grace_sup = elevate_grace_until_ms.clone();
        let active_mon_sup = active_monitor.clone();
        let desired_sup = desired_stream_cfg.clone();
        let shared_tx_sup = shared_outbound_tx.clone();
        let clip_sup = clip_bridge.clone();
        let app_sup = app.clone();
        let ip_sup = target_ip.clone();
        let pin_sup = pin.clone();

        tokio::spawn(async move {
            let seq_base = AtomicU32::new(0);
            let mut cur_reader = first.reader;
            let mut cur_writer = first.writer;
            let mut cur_out_rx = outbound_rx_init;
            let mut cur_out_tx = outbound_tx_init;
            let mut cur_monitors = first.monitors;
            let mut cur_host_is_admin = first.host_is_admin;

            let final_reason = loop {
                let outcome = run_single_tcp_generation(
                    cur_reader,
                    cur_writer,
                    cur_out_rx,
                    cur_out_tx,
                    frame_tx.clone(),
                    clip_sup.clone(),
                    stop_sup.clone(),
                    reconn_sup.clone(),
                    desired_sup.clone(),
                    &cur_monitors,
                    cur_host_is_admin,
                    &seq_base,
                    app_sup.clone(),
                )
                .await;

                if stop_sup.load(Ordering::Relaxed) {
                    break None;
                }

                let in_elevate_grace = now_ms() < elevate_grace_sup.load(Ordering::SeqCst);

                let last_err = match outcome {
                    ConnExitKind::ManualStop => break None,
                    ConnExitKind::PeerRejectedOrKicked(reason) if !in_elevate_grace => {
                        break Some(reason);
                    }
                    ConnExitKind::PeerRejectedOrKicked(reason)
                    | ConnExitKind::NeedReconnect(reason) => reason,
                };

                // 进入无缝后台重连循环（普通网络抖动最多重试 10 次约 15 秒；远端 UAC 提权重启期间最多等待 25 次约 30 秒）
                let max_attempts: u32 = if in_elevate_grace { 25 } else { 10 };
                let mut reconnected: Option<HandshakeSuccess> = None;
                let mut fatal_reject: Option<String> = None;

                for attempt in 1..=max_attempts {
                    if stop_sup.load(Ordering::Relaxed) {
                        break;
                    }
                    let elevating_now = now_ms() < elevate_grace_sup.load(Ordering::SeqCst);
                    let banner_msg = if elevating_now {
                        format!(
                            "正在等待被控端完成管理员提权并恢复连接 ({attempt}/{max_attempts})..."
                        )
                    } else {
                        format!("网络波动导致连接中断，正在自动重连 ({attempt}/{max_attempts})...")
                    };
                    let _ = app_sup.emit(
                        "remote-link-state",
                        RemoteLinkStatePayload {
                            state: "reconnecting".into(),
                            message: banner_msg,
                            attempt,
                            max_attempts,
                        },
                    );

                    if attempt > 1 {
                        let wait_ms = if elevating_now {
                            1100
                        } else {
                            (600 + attempt as u64 * 200).min(1800)
                        };
                        tokio::select! {
                            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                            _ = reconn_sup.notified() => {}
                        }
                    }

                    if stop_sup.load(Ordering::Relaxed) {
                        break;
                    }

                    match dial_and_authenticate(
                        &host_cfg,
                        &ip_sup,
                        target_port,
                        &pin_sup,
                        Duration::from_millis(2600),
                    )
                    .await
                    {
                        Ok(ok) => {
                            reconnected = Some(ok);
                            break;
                        }
                        Err(HandshakeFailure::Rejected(rej)) => {
                            fatal_reject = Some(rej);
                            break;
                        }
                        Err(HandshakeFailure::Transport(_)) => {}
                    }
                }

                if let Some(hs) = reconnected {
                    elevate_grace_sup.store(0, Ordering::SeqCst);
                    let (new_tx, new_rx) = mpsc::channel::<OutboundPacket>(256);

                    // 恢复用户此前切换的显示器索引与画质档位
                    let wanted_mon = active_mon_sup.load(Ordering::Relaxed);
                    let clamped_mon = wanted_mon.min(hs.monitors.len().saturating_sub(1));
                    active_mon_sup.store(clamped_mon, Ordering::Relaxed);
                    if clamped_mon > 0 {
                        let _ = new_tx.try_send(OutboundPacket::Control(
                            ControlMessage::SelectMonitor { index: clamped_mon },
                        ));
                    }

                    let (desired_cfg, _, _) = *desired_sup.lock().unwrap();
                    let _ = new_tx.try_send(OutboundPacket::Control(
                        ControlMessage::SetStreamConfig {
                            fps: desired_cfg.fps,
                            quality: desired_cfg.quality,
                            scale_percent: desired_cfg.scale_percent,
                        },
                    ));

                    *shared_tx_sup.lock().unwrap() = new_tx.clone();
                    cur_reader = hs.reader;
                    cur_writer = hs.writer;
                    cur_out_rx = new_rx;
                    cur_out_tx = new_tx;
                    cur_monitors = hs.monitors.clone();
                    cur_host_is_admin = hs.host_is_admin;

                    let _ = app_sup.emit(
                        "remote-monitors-updated",
                        serde_json::json!({
                            "monitors": hs.monitors,
                            "active_index": clamped_mon
                        }),
                    );
                    let _ = app_sup.emit(
                        "remote-link-state",
                        RemoteLinkStatePayload {
                            state: "ok".into(),
                            message: String::new(),
                            attempt: 0,
                            max_attempts: 0,
                        },
                    );
                    let _ = app_sup.emit(
                        "remote-host-status",
                        RemoteHostStatusPayload {
                            code: "ok".into(),
                            message: String::new(),
                            can_elevate: false,
                            host_is_admin: hs.host_is_admin,
                        },
                    );
                    continue;
                }

                break Some(fatal_reject.unwrap_or(last_err));
            };

            let was_manual = stop_sup.swap(true, Ordering::SeqCst);
            *active_holder.lock().unwrap() = None;
            if !was_manual {
                if let Some(reason) = final_reason {
                    let _ = app_sup.emit("remote-session-closed", reason);
                }
            }
        });

        *self.active.lock().unwrap() = Some(ActiveClientInner {
            outbound_tx: shared_outbound_tx,
            frame_rx,
            clip_bridge,
            stop_flag,
            reconnect_notify,
            elevate_grace_until_ms,
            active_monitor,
            desired_stream_cfg,
        });

        Ok(SessionConnectedPayload {
            target_ip,
            target_port,
            host_name: initial_host_name,
            monitors: initial_monitors,
            active_monitor: 0,
            host_is_admin: initial_host_is_admin,
        })
    }

    pub async fn disconnect(&self) {
        let prev = self.active.lock().unwrap().take();
        if let Some(inner) = prev {
            inner.stop_flag.store(true, Ordering::SeqCst);
            inner.reconnect_notify.notify_waiters();
            let tx = inner.outbound_tx.lock().unwrap().clone();
            let _ = tx
                .send(OutboundPacket::Control(ControlMessage::Disconnect {
                    reason: None,
                }))
                .await;
        }
    }

    pub fn reconnect_now(&self) -> Result<(), String> {
        let guard = self.active.lock().unwrap();
        let inner = guard
            .as_ref()
            .ok_or_else(|| "当前没有活动的远控会话".to_string())?;
        inner.reconnect_notify.notify_one();
        Ok(())
    }

    pub fn request_remote_elevate(&self) -> Result<(), String> {
        {
            let guard = self.active.lock().unwrap();
            let inner = guard
                .as_ref()
                .ok_or_else(|| "当前没有活动的远控会话".to_string())?;
            inner
                .elevate_grace_until_ms
                .store(now_ms() + 30_000, Ordering::SeqCst);
        }
        self.send_control_fast(ControlMessage::RequestHostElevate)
    }

    pub fn select_monitor(&self, index: usize) -> Result<(), String> {
        {
            let guard = self.active.lock().unwrap();
            let inner = guard
                .as_ref()
                .ok_or_else(|| "当前没有活动的远控会话".to_string())?;
            inner.active_monitor.store(index, Ordering::SeqCst);
        }
        self.send_control_fast(ControlMessage::SelectMonitor { index })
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
            guard.as_ref().map(|i| {
                (
                    i.clip_bridge.clone(),
                    i.outbound_tx.lock().unwrap().clone(),
                )
            })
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
            let inner = guard
                .as_ref()
                .ok_or_else(|| "当前没有活动的远控会话".to_string())?;
            let cloned = inner.outbound_tx.lock().unwrap().clone();
            cloned
        };
        // 优先使用 try_send 严格保持鼠标按下/抬起/按键顺序且零线程阻塞；仅当缓冲瞬间满载时对关键离散事件异步排队
        match msg {
            ControlMessage::MouseMove { .. } => {
                let _ = tx.try_send(OutboundPacket::Control(msg));
                Ok(())
            }
            other => {
                if let Err(tokio::sync::mpsc::error::TrySendError::Full(pkt)) =
                    tx.try_send(OutboundPacket::Control(other))
                {
                    tauri::async_runtime::spawn(async move {
                        let _ = tx.send(pkt).await;
                    });
                }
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

        {
            let borrowed = rx.borrow_and_update();
            if let Some(f) = borrowed.as_ref() {
                if f.seq != last_seq {
                    return Ok(pack_frame(f));
                }
            }
        }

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
            let inner = guard
                .as_ref()
                .ok_or_else(|| "当前没有活动的远控连接".to_string())?;
            let cloned = inner.outbound_tx.lock().unwrap().clone();
            cloned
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
                proto_ver: Some(PROTOCOL_VERSION),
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
