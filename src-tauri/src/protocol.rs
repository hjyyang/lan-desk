use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const DISCOVERY_PORT: u16 = 41234;
pub const SERVICE_PORT: u16 = 41235;
pub const MAX_PACKET_SIZE: usize = 32 * 1024 * 1024; // 32 MB
pub const PROTOCOL_VERSION: u32 = 2;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketKind {
    ControlJson = 1,
    VideoFrame = 2,
    FileChunk = 3,
}

impl PacketKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::ControlJson),
            2 => Some(Self::VideoFrame),
            3 => Some(Self::FileChunk),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    RemoteDesktop,
    FileOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorDescriptor {
    pub index: usize,
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseBtn {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct StreamConfig {
    pub fps: u32,
    pub quality: u8,
    pub scale_percent: u8,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            fps: 30,
            quality: 75,
            scale_percent: 100,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    AuthRequest {
        client_name: String,
        client_id: String,
        pin: String,
        mode: SessionMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proto_ver: Option<u32>,
    },
    AuthResponse {
        accepted: bool,
        reason: Option<String>,
        host_name: String,
        monitors: Vec<MonitorDescriptor>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        proto_ver: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host_is_admin: Option<bool>,
    },
    MonitorList {
        monitors: Vec<MonitorDescriptor>,
        active_index: usize,
    },
    SelectMonitor {
        index: usize,
    },
    SetStreamConfig {
        fps: u32,
        quality: u8,
        scale_percent: u8,
    },
    MouseMove {
        x_norm: f64,
        y_norm: f64,
    },
    MouseButton {
        button: MouseBtn,
        down: bool,
        x_norm: f64,
        y_norm: f64,
    },
    MouseWheel {
        delta_x: i32,
        delta_y: i32,
    },
    KeyEvent {
        code: String,
        down: bool,
    },
    SpecialKeyCombo {
        combo: String,
    },
    ClipboardText {
        text: String,
        content_hash: u64,
    },
    FileStart {
        transfer_id: String,
        file_name: String,
        total_bytes: u64,
    },
    FileComplete {
        transfer_id: String,
    },
    FileSavedAck {
        transfer_id: String,
        file_name: String,
        saved_path: String,
        success: bool,
        error: Option<String>,
    },
    Ping {
        timestamp_ms: u64,
    },
    Pong {
        timestamp_ms: u64,
    },
    HostStatus {
        code: String,
        message: String,
        #[serde(default)]
        can_elevate: bool,
    },
    RequestHostElevate,
    Disconnect {
        reason: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone)]
pub struct VideoFrameData {
    pub seq: u32,
    pub monitor_index: u16,
    pub width: u16,
    pub height: u16,
    pub cursor_x_norm: u16,
    pub cursor_y_norm: u16,
    pub cursor_shape: u8,
    pub jpeg: Vec<u8>,
}

impl VideoFrameData {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(14 + self.jpeg.len());
        let packed_mon = ((self.cursor_shape as u16) << 8) | (self.monitor_index & 0x00FF);
        buf.extend_from_slice(&self.seq.to_be_bytes());
        buf.extend_from_slice(&packed_mon.to_be_bytes());
        buf.extend_from_slice(&self.width.to_be_bytes());
        buf.extend_from_slice(&self.height.to_be_bytes());
        buf.extend_from_slice(&self.cursor_x_norm.to_be_bytes());
        buf.extend_from_slice(&self.cursor_y_norm.to_be_bytes());
        buf.extend_from_slice(&self.jpeg);
        buf
    }

    pub fn decode(data: &[u8]) -> Result<Self, String> {
        if data.len() < 14 {
            return Err("视频帧数据头长度不足".into());
        }
        let seq = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
        let packed_mon = u16::from_be_bytes([data[4], data[5]]);
        let monitor_index = packed_mon & 0x00FF;
        let cursor_shape = (packed_mon >> 8) as u8;
        let width = u16::from_be_bytes([data[6], data[7]]);
        let height = u16::from_be_bytes([data[8], data[9]]);
        let cursor_x_norm = u16::from_be_bytes([data[10], data[11]]);
        let cursor_y_norm = u16::from_be_bytes([data[12], data[13]]);
        let jpeg = data[14..].to_vec();
        Ok(Self {
            seq,
            monitor_index,
            width,
            height,
            cursor_x_norm,
            cursor_y_norm,
            cursor_shape,
            jpeg,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FileChunkData {
    pub transfer_id: String,
    #[allow(dead_code)]
    pub offset: u64,
    pub data: Vec<u8>,
}

impl FileChunkData {
    pub fn encode(transfer_id: &str, offset: u64, chunk: &[u8]) -> Vec<u8> {
        let id_bytes = transfer_id.as_bytes();
        let id_len = id_bytes.len().min(255) as u8;
        let mut buf = Vec::with_capacity(1 + id_len as usize + 8 + chunk.len());
        buf.push(id_len);
        buf.extend_from_slice(&id_bytes[..id_len as usize]);
        buf.extend_from_slice(&offset.to_be_bytes());
        buf.extend_from_slice(chunk);
        buf
    }

    pub fn decode(raw: &[u8]) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("文件分块为空".into());
        }
        let id_len = raw[0] as usize;
        if raw.len() < 1 + id_len + 8 {
            return Err("文件分块头长度不足".into());
        }
        let transfer_id = String::from_utf8_lossy(&raw[1..1 + id_len]).to_string();
        let mut off_bytes = [0u8; 8];
        off_bytes.copy_from_slice(&raw[1 + id_len..1 + id_len + 8]);
        let offset = u64::from_be_bytes(off_bytes);
        let data = raw[1 + id_len + 8..].to_vec();
        Ok(Self {
            transfer_id,
            offset,
            data,
        })
    }
}

#[derive(Debug)]
pub enum WirePacket {
    Control(ControlMessage),
    Video(VideoFrameData),
    FileChunk(FileChunkData),
}

pub async fn write_packet<W: AsyncWrite + Unpin>(
    writer: &mut W,
    kind: PacketKind,
    payload: &[u8],
) -> Result<(), String> {
    if payload.len() > MAX_PACKET_SIZE {
        return Err(format!("数据包过大: {} 字节", payload.len()));
    }
    let mut header = [0u8; 5];
    header[0] = kind as u8;
    header[1..5].copy_from_slice(&(payload.len() as u32).to_be_bytes());

    // 关键防断连优化：在开启 TCP_NODELAY 时，若将 5 字节包头与小载荷拆成两次 write_all 系统调用，
    // 会产生两个独立的 TCP 报文段；在 Wi-Fi 抖动环境下，两个报文段极易跨过旧版被控端 (<= v0.1.11)
    // 400ms 的 read_packet 超时边界，导致旧版被控端丢失 5 字节包头并报协议错位主动断开连接。
    // 将 <= 64KB 的包头与载荷合并为单次 write_all 发送，确保控制包封装在同一 TCP 报文段内原子到达，同时减少一半无线发包率。
    if payload.len() <= 64 * 1024 {
        let mut frame = Vec::with_capacity(5 + payload.len());
        frame.extend_from_slice(&header);
        frame.extend_from_slice(payload);
        writer
            .write_all(&frame)
            .await
            .map_err(|e| format!("写入数据包失败: {e}"))?;
    } else {
        writer
            .write_all(&header)
            .await
            .map_err(|e| format!("写入包头失败: {e}"))?;
        writer
            .write_all(payload)
            .await
            .map_err(|e| format!("写入载荷失败: {e}"))?;
    }
    Ok(())
}

pub async fn write_control<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &ControlMessage,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(msg).map_err(|e| format!("序列化控制消息失败: {e}"))?;
    write_packet(writer, PacketKind::ControlJson, &bytes).await
}

pub async fn read_packet<R: AsyncRead + Unpin>(reader: &mut R) -> Result<WirePacket, String> {
    let mut header = [0u8; 5];
    reader
        .read_exact(&mut header)
        .await
        .map_err(|e| format!("读取包头断开: {e}"))?;
    let kind = PacketKind::from_u8(header[0])
        .ok_or_else(|| format!("未知数据包类型: {}", header[0]))?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_PACKET_SIZE {
        return Err(format!("收到超大非法数据包: {} 字节", len));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(|e| format!("读取载荷断开: {e}"))?;

    match kind {
        PacketKind::ControlJson => {
            let msg: ControlMessage = serde_json::from_slice(&payload)
                .map_err(|e| format!("解析控制消息失败: {e}"))?;
            Ok(WirePacket::Control(msg))
        }
        PacketKind::VideoFrame => Ok(WirePacket::Video(VideoFrameData::decode(&payload)?)),
        PacketKind::FileChunk => Ok(WirePacket::FileChunk(FileChunkData::decode(&payload)?)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_protocol_backward_and_forward_compatibility() {
        // 旧版 v0.1.13 AuthRequest (不含 proto_ver) 可被新版正常解析
        let legacy_req = r#"{"type":"auth_request","client_name":"WinA","client_id":"id-1","pin":"","mode":"remote_desktop"}"#;
        let parsed_req: ControlMessage = serde_json::from_str(legacy_req).unwrap();
        match parsed_req {
            ControlMessage::AuthRequest { proto_ver, .. } => assert_eq!(proto_ver, None),
            other => panic!("unexpected: {other:?}"),
        }

        // 旧版结构忽略未知新增字段验证，且未来未知消息类型自动回退为 Unknown 不断连
        let future_msg = r#"{"type":"future_new_command","foo":123,"bar":"baz"}"#;
        let parsed_unknown: ControlMessage = serde_json::from_str(future_msg).unwrap();
        assert!(matches!(parsed_unknown, ControlMessage::Unknown));
    }
}
