export interface LocalHostConfig {
  device_id: string;
  device_name: string;
  service_port: number;
  allow_remote: boolean;
  pin: string;
  receive_dir: string;
  sync_clipboard: boolean;
  close_action?: "ask" | "minimize" | "exit";
  scan_targets?: string[];
  auto_elevate?: boolean;
}

export interface ActiveHostSessionInfo {
  session_id: string;
  client_name: string;
  client_ip: string;
  mode: "remote_desktop" | "file_only";
}

export interface LocalStatusResponse {
  config: LocalHostConfig;
  lan_ips: string[];
  active_host_sessions: ActiveHostSessionInfo[];
  autostart: boolean;
  is_admin?: boolean;
  is_windows?: boolean;
}

export interface PeerDevice {
  device_id: string;
  device_name: string;
  ip: string;
  all_ips: string[];
  service_port: number;
  allow_remote: boolean;
  requires_pin: boolean;
  last_seen_ms: number;
  is_cross_subnet?: boolean;
}

export interface MonitorDescriptor {
  index: number;
  name: string;
  width: number;
  height: number;
  left: number;
  top: number;
  is_primary: boolean;
}

export interface SessionConnectedPayload {
  target_ip: string;
  target_port: number;
  host_name: string;
  monitors: MonitorDescriptor[];
  active_monitor: number;
  host_is_admin?: boolean;
}

export interface RemoteHostStatusPayload {
  code: "ok" | "uipi_blocked" | "secure_desktop" | "elevating" | string;
  message: string;
  can_elevate: boolean;
  host_is_admin: boolean;
}

export interface RemoteLinkStatePayload {
  state: "ok" | "stalled" | "reconnecting" | string;
  message: string;
  attempt: number;
  max_attempts: number;
}

export interface SessionStatsPayload {
  rtt_ms: number;
  fps: number;
  kbps: number;
  width: number;
  height: number;
}

export interface TransferProgressEvent {
  transfer_id: string;
  file_name: string;
  direction: "send" | "receive";
  transferred_bytes: number;
  total_bytes: number;
  speed_bps: number;
  status: "transferring" | "completed" | "error";
  saved_path?: string | null;
  error?: string | null;
}

export interface QualityPreset {
  id: string;
  label: string;
  fps: number;
  quality: number;
  scale_percent: number;
  adaptive?: boolean;
}

export interface UpdateCheckInfo {
  current_version: string;
  version: string;
  notes: string;
  release_url: string;
  portable_url?: string | null;
  can_auto_install: boolean;
}

export interface UpdateProgressPayload {
  downloaded_bytes: number;
  total_bytes?: number | null;
  phase: "downloading" | "installing";
}

export const QUALITY_PRESETS: QualityPreset[] = [
  { id: "wifi", label: "无线流畅", fps: 24, quality: 54, scale_percent: 75, adaptive: false },
  { id: "fast", label: "极速 60帧", fps: 60, quality: 62, scale_percent: 75, adaptive: false },
  { id: "balanced", label: "均衡 30帧", fps: 30, quality: 76, scale_percent: 100, adaptive: false },
  { id: "hd", label: "高清原画", fps: 30, quality: 92, scale_percent: 100, adaptive: false },
  { id: "ultra", label: "超清 60帧", fps: 60, quality: 90, scale_percent: 100, adaptive: false },
  { id: "auto", label: "自动适应", fps: 30, quality: 82, scale_percent: 100, adaptive: true },
];
