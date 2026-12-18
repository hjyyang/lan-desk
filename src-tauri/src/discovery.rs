use crate::protocol::DISCOVERY_PORT;
use if_addrs::{get_if_addrs, IfAddr};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::net::UdpSocket;
use tokio::sync::Notify;

const MAGIC: &str = "LANDESK_V1";
const PEER_TTL_MS: u64 = 8_000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalHostConfig {
    pub device_id: String,
    pub device_name: String,
    pub service_port: u16,
    pub allow_remote: bool,
    pub pin: String,
    pub receive_dir: String,
    pub sync_clipboard: bool,
    #[serde(default = "default_close_action")]
    pub close_action: String,
}

pub fn default_close_action() -> String {
    "ask".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BeaconKind {
    Announce,
    Probe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveryPacket {
    magic: String,
    kind: BeaconKind,
    device_id: String,
    device_name: String,
    ips: Vec<String>,
    service_port: u16,
    allow_remote: bool,
    requires_pin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerDevice {
    pub device_id: String,
    pub device_name: String,
    pub ip: String,
    pub all_ips: Vec<String>,
    pub service_port: u16,
    pub allow_remote: bool,
    pub requires_pin: bool,
    pub last_seen_ms: u64,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 获取本机局域网 IPv4 地址以及所有子网定向广播地址
pub fn get_lan_ipv4_and_broadcasts() -> (Vec<String>, Vec<Ipv4Addr>) {
    let mut ips = Vec::new();
    let mut broadcasts = vec![Ipv4Addr::BROADCAST];

    if let Ok(ifaces) = get_if_addrs() {
        for iface in ifaces {
            if iface.is_loopback() {
                continue;
            }
            if let IfAddr::V4(v4) = iface.addr {
                let octets = v4.ip.octets();
                // 跳过 APIPA 169.254.x.x 无效链路地址
                if octets[0] == 169 && octets[1] == 254 {
                    continue;
                }
                let ip_str = v4.ip.to_string();
                if !ips.contains(&ip_str) {
                    ips.push(ip_str);
                }
                let ip_u32 = u32::from(v4.ip);
                let mask_u32 = u32::from(v4.netmask);
                if mask_u32 != 0 {
                    let bcast = Ipv4Addr::from(ip_u32 | !mask_u32);
                    if !broadcasts.contains(&bcast) {
                        broadcasts.push(bcast);
                    }
                }
            }
        }
    }

    // 把常见局域网网段 192.168.x.x / 10.x.x.x 排在前面
    ips.sort_by_key(|ip| {
        if ip.starts_with("192.168.") {
            0
        } else if ip.starts_with("10.") {
            1
        } else if ip.starts_with("172.") {
            2
        } else {
            3
        }
    });

    (ips, broadcasts)
}

pub struct DiscoveryService {
    pub peers: Arc<RwLock<HashMap<String, PeerDevice>>>,
    probe_notify: Arc<Notify>,
}

impl DiscoveryService {
    pub fn start(
        app: Option<AppHandle>,
        host_cfg: Arc<RwLock<LocalHostConfig>>,
    ) -> Result<Self, String> {
        let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
            .map_err(|e| format!("创建 UDP 套接字失败: {e}"))?;
        let _ = socket.set_reuse_address(true);
        let _ = socket.set_broadcast(true);
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("设置 UDP 非阻塞失败: {e}"))?;

        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT);
        socket
            .bind(&bind_addr.into())
            .map_err(|e| format!("绑定局域网发现端口 {DISCOVERY_PORT} 失败: {e}"))?;

        let std_sock: std::net::UdpSocket = socket.into();
        let peers: Arc<RwLock<HashMap<String, PeerDevice>>> = Arc::new(RwLock::new(HashMap::new()));
        let probe_notify = Arc::new(Notify::new());

        let peers_clone = peers.clone();
        let notify_clone = probe_notify.clone();

        let spawn_future = async move {
            let udp = match UdpSocket::from_std(std_sock) {
                Ok(u) => Arc::new(u),
                Err(e) => {
                    eprintln!("初始化异步 UDP 失败: {e}");
                    return;
                }
            };

            // 任务 1：定期广播心跳 + 响应手动刷新探测
            let udp_tx = udp.clone();
            let cfg_tx = host_cfg.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(2));
                loop {
                    let is_probe = tokio::select! {
                        _ = ticker.tick() => false,
                        _ = notify_clone.notified() => true,
                    };

                    let (ips, broadcasts) = get_lan_ipv4_and_broadcasts();
                    let pkt = {
                        let cfg = cfg_tx.read().unwrap();
                        DiscoveryPacket {
                            magic: MAGIC.to_string(),
                            kind: if is_probe {
                                BeaconKind::Probe
                            } else {
                                BeaconKind::Announce
                            },
                            device_id: cfg.device_id.clone(),
                            device_name: cfg.device_name.clone(),
                            ips,
                            service_port: cfg.service_port,
                            allow_remote: cfg.allow_remote,
                            requires_pin: !cfg.pin.trim().is_empty(),
                        }
                    };

                    if let Ok(bytes) = serde_json::to_vec(&pkt) {
                        for bcast in broadcasts {
                            let target = SocketAddr::V4(SocketAddrV4::new(bcast, DISCOVERY_PORT));
                            let _ = udp_tx.send_to(&bytes, target).await;
                        }
                    }
                }
            });

            // 任务 2：清理过期离线设备
            let peers_clean = peers_clone.clone();
            let app_clean = app.clone();
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(Duration::from_secs(3));
                loop {
                    interval.tick().await;
                    let cutoff = now_ms().saturating_sub(PEER_TTL_MS);
                    let mut changed = false;
                    let list = {
                        let mut map = peers_clean.write().unwrap();
                        let before = map.len();
                        map.retain(|_, p| p.last_seen_ms >= cutoff);
                        if map.len() != before {
                            changed = true;
                        }
                        let mut v: Vec<PeerDevice> = map.values().cloned().collect();
                        v.sort_by(|a, b| a.device_name.cmp(&b.device_name));
                        v
                    };
                    if changed {
                        if let Some(a) = app_clean.as_ref() {
                            let _ = a.emit("peers-updated", &list);
                        }
                    }
                }
            });

            // 任务 3：接收局域网其他设备广播与探测
            let mut buf = [0u8; 4096];
            loop {
                let (len, src_addr) = match udp.recv_from(&mut buf).await {
                    Ok(res) => res,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        continue;
                    }
                };

                let pkt: DiscoveryPacket = match serde_json::from_slice(&buf[..len]) {
                    Ok(p) => p,
                    Err(_) => continue,
                };

                if pkt.magic != MAGIC {
                    continue;
                }

                let self_id = host_cfg.read().unwrap().device_id.clone();
                if pkt.device_id == self_id {
                    continue;
                }

                // 如果对方发来 Probe 刷新请求，立即单播回应本机信息
                if matches!(pkt.kind, BeaconKind::Probe) {
                    let (ips, _) = get_lan_ipv4_and_broadcasts();
                    let reply = {
                        let cfg = host_cfg.read().unwrap();
                        DiscoveryPacket {
                            magic: MAGIC.to_string(),
                            kind: BeaconKind::Announce,
                            device_id: cfg.device_id.clone(),
                            device_name: cfg.device_name.clone(),
                            ips,
                            service_port: cfg.service_port,
                            allow_remote: cfg.allow_remote,
                            requires_pin: !cfg.pin.trim().is_empty(),
                        }
                    };
                    if let Ok(bytes) = serde_json::to_vec(&reply) {
                        let _ = udp.send_to(&bytes, src_addr).await;
                    }
                }

                let src_ip = match src_addr.ip() {
                    std::net::IpAddr::V4(v4) if !v4.is_unspecified() => v4.to_string(),
                    _ => pkt.ips.first().cloned().unwrap_or_default(),
                };

                if src_ip.is_empty() {
                    continue;
                }

                let peer = PeerDevice {
                    device_id: pkt.device_id.clone(),
                    device_name: pkt.device_name,
                    ip: src_ip,
                    all_ips: pkt.ips,
                    service_port: pkt.service_port,
                    allow_remote: pkt.allow_remote,
                    requires_pin: pkt.requires_pin,
                    last_seen_ms: now_ms(),
                };

                let list = {
                    let mut map = peers_clone.write().unwrap();
                    map.insert(pkt.device_id, peer);
                    let mut v: Vec<PeerDevice> = map.values().cloned().collect();
                    v.sort_by(|a, b| a.device_name.cmp(&b.device_name));
                    v
                };

                if let Some(a) = app.as_ref() {
                    let _ = a.emit("peers-updated", &list);
                }
            }
        };

        tauri::async_runtime::spawn(spawn_future);

        Ok(Self {
            peers,
            probe_notify,
        })
    }

    pub fn trigger_probe(&self) {
        self.probe_notify.notify_one();
    }

    pub fn list_peers(&self) -> Vec<PeerDevice> {
        let map = self.peers.read().unwrap();
        let mut v: Vec<PeerDevice> = map.values().cloned().collect();
        v.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        v
    }
}
