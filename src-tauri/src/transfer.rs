use crate::protocol::{ControlMessage, FileChunkData, PacketKind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;
use tauri::{AppHandle, Emitter};
use tokio::fs::{self, File};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;
use uuid::Uuid;

pub const FILE_CHUNK_SIZE: usize = 256 * 1024; // 256 KB

#[derive(Debug)]
pub enum OutboundPacket {
    Control(ControlMessage),
    Raw(PacketKind, Vec<u8>),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferProgressEvent {
    pub transfer_id: String,
    pub file_name: String,
    pub direction: String, // "send" | "receive"
    pub transferred_bytes: u64,
    pub total_bytes: u64,
    pub speed_bps: u64,
    pub status: String, // "transferring" | "completed" | "error"
    pub saved_path: Option<String>,
    pub error: Option<String>,
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unnamed_file".to_string());

    let cleaned: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();

    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "received_file.bin".to_string()
    } else {
        trimmed.to_string()
    }
}

fn resolve_unique_path(dir: &Path, clean_name: &str) -> PathBuf {
    let candidate = dir.join(clean_name);
    if !candidate.exists() {
        return candidate;
    }

    let path_obj = Path::new(clean_name);
    let stem = path_obj
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| clean_name.to_string());
    let ext = path_obj
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();

    for i in 1..10_000 {
        let next = dir.join(format!("{stem} ({i}){ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}_{}{ext}", Uuid::new_v4()))
}

struct ActiveIncoming {
    file_name: String,
    target_path: PathBuf,
    file: File,
    received_bytes: u64,
    total_bytes: u64,
    started_at: Instant,
    last_emit: Instant,
}

pub struct IncomingFileReceiver {
    active: HashMap<String, ActiveIncoming>,
    app: Option<AppHandle>,
}

impl IncomingFileReceiver {
    pub fn new(app: Option<AppHandle>) -> Self {
        Self {
            active: HashMap::new(),
            app,
        }
    }

    fn emit_progress(&self, ev: TransferProgressEvent) {
        if let Some(a) = self.app.as_ref() {
            let _ = a.emit("file-transfer-progress", ev);
        }
    }

    pub async fn handle_start(
        &mut self,
        receive_dir: &str,
        transfer_id: String,
        file_name: String,
        total_bytes: u64,
    ) -> Option<ControlMessage> {
        let dir = PathBuf::from(receive_dir);
        if let Err(e) = fs::create_dir_all(&dir).await {
            let err_msg = format!("创建接收目录失败: {e}");
            self.emit_progress(TransferProgressEvent {
                transfer_id: transfer_id.clone(),
                file_name: file_name.clone(),
                direction: "receive".into(),
                transferred_bytes: 0,
                total_bytes,
                speed_bps: 0,
                status: "error".into(),
                saved_path: None,
                error: Some(err_msg.clone()),
            });
            return Some(ControlMessage::FileSavedAck {
                transfer_id,
                file_name,
                saved_path: String::new(),
                success: false,
                error: Some(err_msg),
            });
        }

        let clean_name = sanitize_filename(&file_name);
        let target_path = resolve_unique_path(&dir, &clean_name);

        match File::create(&target_path).await {
            Ok(file) => {
                let now = Instant::now();
                self.emit_progress(TransferProgressEvent {
                    transfer_id: transfer_id.clone(),
                    file_name: clean_name.clone(),
                    direction: "receive".into(),
                    transferred_bytes: 0,
                    total_bytes,
                    speed_bps: 0,
                    status: "transferring".into(),
                    saved_path: Some(target_path.to_string_lossy().to_string()),
                    error: None,
                });
                self.active.insert(
                    transfer_id,
                    ActiveIncoming {
                        file_name: clean_name,
                        target_path,
                        file,
                        received_bytes: 0,
                        total_bytes,
                        started_at: now,
                        last_emit: now,
                    },
                );
                None
            }
            Err(e) => {
                let err_msg = format!("创建文件失败: {e}");
                Some(ControlMessage::FileSavedAck {
                    transfer_id,
                    file_name,
                    saved_path: String::new(),
                    success: false,
                    error: Some(err_msg),
                })
            }
        }
    }

    pub async fn handle_chunk(&mut self, chunk: FileChunkData) {
        if let Some(entry) = self.active.get_mut(&chunk.transfer_id) {
            if entry.file.write_all(&chunk.data).await.is_ok() {
                entry.received_bytes += chunk.data.len() as u64;
                if entry.last_emit.elapsed().as_millis() >= 100 {
                    let secs = entry.started_at.elapsed().as_secs_f64().max(0.001);
                    let speed_bps = (entry.received_bytes as f64 / secs) as u64;
                    entry.last_emit = Instant::now();
                    let ev = TransferProgressEvent {
                        transfer_id: chunk.transfer_id,
                        file_name: entry.file_name.clone(),
                        direction: "receive".into(),
                        transferred_bytes: entry.received_bytes,
                        total_bytes: entry.total_bytes,
                        speed_bps,
                        status: "transferring".into(),
                        saved_path: Some(entry.target_path.to_string_lossy().to_string()),
                        error: None,
                    };
                    self.emit_progress(ev);
                }
            }
        }
    }

    pub async fn handle_complete(&mut self, transfer_id: String) -> Option<ControlMessage> {
        if let Some(mut entry) = self.active.remove(&transfer_id) {
            let _ = entry.file.flush().await;
            let secs = entry.started_at.elapsed().as_secs_f64().max(0.001);
            let speed_bps = (entry.received_bytes as f64 / secs) as u64;
            let saved_path = entry.target_path.to_string_lossy().to_string();

            self.emit_progress(TransferProgressEvent {
                transfer_id: transfer_id.clone(),
                file_name: entry.file_name.clone(),
                direction: "receive".into(),
                transferred_bytes: entry.received_bytes,
                total_bytes: entry.total_bytes,
                speed_bps,
                status: "completed".into(),
                saved_path: Some(saved_path.clone()),
                error: None,
            });

            return Some(ControlMessage::FileSavedAck {
                transfer_id,
                file_name: entry.file_name,
                saved_path,
                success: true,
                error: None,
            });
        }
        None
    }
}

/// 异步流式读取本地文件并按 256KB 分块发送到输出通道
pub async fn stream_files_to_peer(
    paths: Vec<PathBuf>,
    tx: mpsc::Sender<OutboundPacket>,
    app: AppHandle,
) -> Result<(), String> {
    for path in paths {
        if !path.is_file() {
            continue;
        }
        let meta = fs::metadata(&path)
            .await
            .map_err(|e| format!("读取文件属性失败 ({}): {e}", path.display()))?;
        let total_bytes = meta.len();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "file.bin".into());
        let transfer_id = Uuid::new_v4().to_string();

        tx.send(OutboundPacket::Control(ControlMessage::FileStart {
            transfer_id: transfer_id.clone(),
            file_name: file_name.clone(),
            total_bytes,
        }))
        .await
        .map_err(|_| "远控连接已断开".to_string())?;

        let mut file = File::open(&path)
            .await
            .map_err(|e| format!("打开文件失败: {e}"))?;

        let started_at = Instant::now();
        let mut last_emit = Instant::now();
        let mut offset = 0u64;
        let mut buf = vec![0u8; FILE_CHUNK_SIZE];

        let _ = app.emit(
            "file-transfer-progress",
            TransferProgressEvent {
                transfer_id: transfer_id.clone(),
                file_name: file_name.clone(),
                direction: "send".into(),
                transferred_bytes: 0,
                total_bytes,
                speed_bps: 0,
                status: "transferring".into(),
                saved_path: None,
                error: None,
            },
        );

        loop {
            let n = file
                .read(&mut buf)
                .await
                .map_err(|e| format!("读取文件数据块失败: {e}"))?;
            if n == 0 {
                break;
            }
            let encoded = FileChunkData::encode(&transfer_id, offset, &buf[..n]);
            tx.send(OutboundPacket::Raw(PacketKind::FileChunk, encoded))
                .await
                .map_err(|_| "发送文件过程中连接断开".to_string())?;

            offset += n as u64;
            if last_emit.elapsed().as_millis() >= 100 {
                let secs = started_at.elapsed().as_secs_f64().max(0.001);
                let speed_bps = (offset as f64 / secs) as u64;
                last_emit = Instant::now();
                let _ = app.emit(
                    "file-transfer-progress",
                    TransferProgressEvent {
                        transfer_id: transfer_id.clone(),
                        file_name: file_name.clone(),
                        direction: "send".into(),
                        transferred_bytes: offset,
                        total_bytes,
                        speed_bps,
                        status: "transferring".into(),
                        saved_path: None,
                        error: None,
                    },
                );
            }
        }

        tx.send(OutboundPacket::Control(ControlMessage::FileComplete {
            transfer_id: transfer_id.clone(),
        }))
        .await
        .map_err(|_| "发送完成确认时连接断开".to_string())?;

        let secs = started_at.elapsed().as_secs_f64().max(0.001);
        let speed_bps = (offset as f64 / secs) as u64;
        let _ = app.emit(
            "file-transfer-progress",
            TransferProgressEvent {
                transfer_id,
                file_name,
                direction: "send".into(),
                transferred_bytes: offset,
                total_bytes,
                speed_bps,
                status: "completed".into(),
                saved_path: None,
                error: None,
            },
        );
    }
    Ok(())
}
