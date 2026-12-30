use crate::protocol::DISCOVERY_PORT;
use if_addrs::{get_if_addrs, IfAddr};
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};
use tokio::net::UdpSocket;
use tokio::sync::Notify;

const MAGIC: &str = "LANDESK_V1";
const PEER_TTL_MS: u64 = 8_000;
const MAX_SCAN_TARGETS: usize = 64;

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
    #[serde(default)]
    pub scan_targets: Vec<String>,
    #[serde(default = "default_auto_elevate")]
    pub auto_elevate: bool,
}

pub fn default_close_action() -> String {
    "ask".to_string()
}

pub fn default_auto_elevate() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedScanTarget {
    Single(Ipv4Addr),
    Range {
        start: u32,
        end: u32,
        directed_bcast: Option<Ipv4Addr>,
    },
}

fn validate_unicast_ipv4(ip: Ipv4Addr) -> Result<(), String> {
    if ip.is_loopback() {
        return Err("无需添加 127.x.x.x 本机回环地址".to_string());
    }
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return Err(format!("无效的单播 IPv4 地址: {ip}"));
    }
    let oct = ip.octets();
    if oct[0] == 169 && oct[1] == 254 {
        return Err("不支持 169.254.x.x 链路本地无效地址".to_string());
    }
    Ok(())
}

/// 解析并规范化跨网段探测目标，支持：
/// - 单机 IP：`192.168.5.248`（兼容附带 `:端口` 如 `192.168.5.248:41235`）
/// - CIDR 网段：`192.168.5.0/24`（支持 `/22` ~ `/32`，最多 1022 台主机）
/// - 通配符网段：`192.168.5.*`（自动规范化为 `192.168.5.0/24`）
/// - 末段区间：`192.168.5.1-254` 或 `192.168.5.10-80`
pub fn parse_and_normalize_scan_target(raw: &str) -> Result<(String, ParsedScanTarget), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入目标 IP 或跨子网网段（例如 192.168.5.248 或 192.168.5.0/24）".to_string());
    }

    // 1. 通配符格式：a.b.c.*
    if let Some(prefix_octets) = trimmed.strip_suffix(".*") {
        let base_str = format!("{prefix_octets}.0");
        let base_ip: Ipv4Addr = base_str
            .parse()
            .map_err(|_| format!("网段格式不正确: {trimmed}（示例: 192.168.5.*）"))?;
        validate_unicast_ipv4(Ipv4Addr::from(u32::from(base_ip) | 1))?;
        return parse_and_normalize_scan_target(&format!("{base_ip}/24"));
    }

    // 2. CIDR 格式：ip/prefix
    if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
        let ip: Ipv4Addr = ip_part
            .trim()
            .parse()
            .map_err(|_| format!("无效的网段 IP: {}", ip_part.trim()))?;
        let prefix: u8 = prefix_part
            .trim()
            .parse()
            .map_err(|_| format!("无效的子网掩码位数: /{}", prefix_part.trim()))?;

        if prefix > 32 {
            return Err("子网掩码位数不能超过 /32".to_string());
        }
        if prefix < 22 {
            return Err(
                "单次扫描网段过大（最大支持 /22 共 1022 台主机），请使用 /24 等更精确的子网"
                    .to_string(),
            );
        }

        if prefix == 32 {
            validate_unicast_ipv4(ip)?;
            return Ok((ip.to_string(), ParsedScanTarget::Single(ip)));
        }

        let mask = !0u32 << (32 - prefix);
        let net = u32::from(ip) & mask;
        let bcast = net | !mask;
        let net_ip = Ipv4Addr::from(net);
        validate_unicast_ipv4(Ipv4Addr::from(net.saturating_add(1)))?;

        let (start, end, directed_bcast) = if prefix == 31 {
            (net, bcast, None)
        } else {
            (net + 1, bcast - 1, Some(Ipv4Addr::from(bcast)))
        };

        let normalized = format!("{net_ip}/{prefix}");
        return Ok((
            normalized,
            ParsedScanTarget::Range {
                start,
                end,
                directed_bcast,
            },
        ));
    }

    // 3. 末段区间格式：a.b.c.start-end
    if trimmed.contains('-') {
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.len() == 4 {
            if let (Ok(a), Ok(b), Ok(c), Some((s_str, e_str))) = (
                parts[0].trim().parse::<u8>(),
                parts[1].trim().parse::<u8>(),
                parts[2].trim().parse::<u8>(),
                parts[3].trim().split_once('-'),
            ) {
                let s_oct: u8 = s_str
                    .trim()
                    .parse()
                    .map_err(|_| format!("无效的起始主机号: {}", s_str.trim()))?;
                let e_oct: u8 = e_str
                    .trim()
                    .parse()
                    .map_err(|_| format!("无效的结束主机号: {}", e_str.trim()))?;
                if s_oct == 0 || e_oct == 255 || s_oct > e_oct {
                    return Err("IP 区间末段需满足 1 <= 起始 <= 结束 <= 254".to_string());
                }
                let first_ip = Ipv4Addr::new(a, b, c, s_oct);
                validate_unicast_ipv4(first_ip)?;
                if s_oct == e_oct {
                    return Ok((first_ip.to_string(), ParsedScanTarget::Single(first_ip)));
                }
                if s_oct == 1 && e_oct == 254 {
                    return parse_and_normalize_scan_target(&format!("{a}.{b}.{c}.0/24"));
                }
                let start = u32::from(first_ip);
                let end = u32::from(Ipv4Addr::new(a, b, c, e_oct));
                return Ok((
                    format!("{a}.{b}.{c}.{s_oct}-{e_oct}"),
                    ParsedScanTarget::Range {
                        start,
                        end,
                        directed_bcast: None,
                    },
                ));
            }
        }
        return Err(format!(
            "无法识别的 IP 区间格式: {trimmed}（示例: 192.168.5.1-254）"
        ));
    }

    // 4. 单机 IPv4（兼容可选的 :port 后缀）
    let ip_only = trimmed
        .split_once(':')
        .map(|(host, _)| host.trim())
        .unwrap_or(trimmed);
    let ip: Ipv4Addr = ip_only.parse().map_err(|_| {
        format!(
            "无效的 IP 或网段格式: {trimmed}（支持如 192.168.5.248、192.168.5.0/24 或 192.168.5.*）"
        )
    })?;
    validate_unicast_ipv4(ip)?;
    Ok((ip.to_string(), ParsedScanTarget::Single(ip)))
}

pub fn target_covers_ip(target: &ParsedScanTarget, ip: Ipv4Addr) -> bool {
    let val = u32::from(ip);
    match target {
        ParsedScanTarget::Single(single) => *single == ip,
        ParsedScanTarget::Range { start, end, .. } => val >= *start && val <= *end,
    }
}

/// 规范化并去重已有目标列表（若已有网段覆盖了某个单机 IP，自动合并冗余单机条目）
pub fn normalize_scan_targets_list(raw_list: &[String]) -> Vec<String> {
    let mut parsed_items: Vec<(String, ParsedScanTarget)> = Vec::new();
    for item in raw_list {
        if let Ok((norm, parsed)) = parse_and_normalize_scan_target(item) {
            if !parsed_items.iter().any(|(n, _)| n == &norm) {
                parsed_items.push((norm, parsed));
            }
        }
        if parsed_items.len() >= MAX_SCAN_TARGETS {
            break;
        }
    }

    let ranges: Vec<ParsedScanTarget> = parsed_items
        .iter()
        .filter_map(|(_, p)| match p {
            ParsedScanTarget::Range { .. } => Some(p.clone()),
            ParsedScanTarget::Single(_) => None,
        })
        .collect();

    parsed_items
        .into_iter()
        .filter(|(_, p)| match p {
            ParsedScanTarget::Single(ip) => !ranges.iter().any(|r| target_covers_ip(r, *ip)),
            ParsedScanTarget::Range { .. } => true,
        })
        .map(|(norm, _)| norm)
        .collect()
}

pub fn max_scan_targets_limit() -> usize {
    MAX_SCAN_TARGETS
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
    #[serde(default)]
    pub is_cross_subnet: bool,
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 获取本机局域网 IPv4 地址、子网定向广播地址与 `(网段地址, 掩码)` 列表
pub fn get_lan_ipv4_subnets_and_broadcasts() -> (Vec<String>, Vec<Ipv4Addr>, Vec<(u32, u32)>) {
    let mut ips = Vec::new();
    let mut broadcasts = vec![Ipv4Addr::BROADCAST];
    let mut subnets = Vec::new();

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
                    let net_u32 = ip_u32 & mask_u32;
                    if !subnets.contains(&(net_u32, mask_u32)) {
                        subnets.push((net_u32, mask_u32));
                    }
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

    (ips, broadcasts, subnets)
}

/// 获取本机局域网 IPv4 地址以及所有子网定向广播地址
pub fn get_lan_ipv4_and_broadcasts() -> (Vec<String>, Vec<Ipv4Addr>) {
    let (ips, broadcasts, _) = get_lan_ipv4_subnets_and_broadcasts();
    (ips, broadcasts)
}

/// 判断目标 IPv4 是否位于本机任一网卡的直连二层子网内
pub fn is_ipv4_in_local_subnets(ip: Ipv4Addr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    let (_, _, subnets) = get_lan_ipv4_subnets_and_broadcasts();
    let val = u32::from(ip);
    subnets
        .into_iter()
        .any(|(net, mask)| (val & mask) == net)
}

#[cfg(target_os = "windows")]
fn disable_windows_udp_connreset(sock: &std::net::UdpSocket) {
    use std::os::windows::io::AsRawSocket;

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAIoctl(
            s: usize,
            dwIoControlCode: u32,
            lpvInBuffer: *const core::ffi::c_void,
            cbInBuffer: u32,
            lpvOutBuffer: *mut core::ffi::c_void,
            cbOutBuffer: u32,
            lpcbBytesReturned: *mut u32,
            lpOverlapped: *mut core::ffi::c_void,
            lpCompletionRoutine: *const core::ffi::c_void,
        ) -> i32;
    }

    const SIO_UDP_CONNRESET: u32 = 0x9800_000C;
    let enable: u32 = 0;
    let mut bytes_returned: u32 = 0;
    unsafe {
        let _ = WSAIoctl(
            sock.as_raw_socket() as usize,
            SIO_UDP_CONNRESET,
            (&enable as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
            core::ptr::null_mut(),
            0,
            &mut bytes_returned,
            core::ptr::null_mut(),
            core::ptr::null(),
        );
    }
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
        let _ = socket.set_send_buffer_size(256 * 1024);
        let _ = socket.set_recv_buffer_size(256 * 1024);
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("设置 UDP 非阻塞失败: {e}"))?;

        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DISCOVERY_PORT);
        socket
            .bind(&bind_addr.into())
            .map_err(|e| format!("绑定局域网发现端口 {DISCOVERY_PORT} 失败: {e}"))?;

        let std_sock: std::net::UdpSocket = socket.into();
        #[cfg(target_os = "windows")]
        disable_windows_udp_connreset(&std_sock);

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

            // 任务 1：定期广播心跳 + 单播保活已记忆跨网段 IP + 周期/按需扫描自定义跨子网网段
            let udp_tx = udp.clone();
            let cfg_tx = host_cfg.clone();
            let peers_for_tx = peers_clone.clone();
            let sweep_running = Arc::new(AtomicBool::new(false));
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(2));
                let mut tick_count: u64 = 0;
                loop {
                    let is_probe = tokio::select! {
                        _ = ticker.tick() => {
                            tick_count = tick_count.wrapping_add(1);
                            false
                        }
                        _ = notify_clone.notified() => true,
                    };

                    let (ips, broadcasts, local_subnets) = get_lan_ipv4_subnets_and_broadcasts();
                    let local_ip_set: HashSet<Ipv4Addr> = ips
                        .iter()
                        .filter_map(|s| s.parse::<Ipv4Addr>().ok())
                        .collect();

                    let (bcast_pkt, probe_pkt, raw_targets) = {
                        let cfg = cfg_tx.read().unwrap();
                        let requires_pin = !cfg.pin.trim().is_empty();
                        let bcast = DiscoveryPacket {
                            magic: MAGIC.to_string(),
                            kind: if is_probe {
                                BeaconKind::Probe
                            } else {
                                BeaconKind::Announce
                            },
                            device_id: cfg.device_id.clone(),
                            device_name: cfg.device_name.clone(),
                            ips: ips.clone(),
                            service_port: cfg.service_port,
                            allow_remote: cfg.allow_remote,
                            requires_pin,
                        };
                        let probe = DiscoveryPacket {
                            kind: BeaconKind::Probe,
                            ..bcast.clone()
                        };
                        (bcast, probe, cfg.scan_targets.clone())
                    };

                    // 1) 本子网二层广播
                    if let Ok(bytes) = serde_json::to_vec(&bcast_pkt) {
                        for bcast in broadcasts {
                            let target = SocketAddr::V4(SocketAddrV4::new(bcast, DISCOVERY_PORT));
                            let _ = udp_tx.send_to(&bytes, target).await;
                        }
                    }

                    // 解析自定义探测目标（单机 IP 与跨子网网段）
                    let mut fast_unicast_ips: HashSet<Ipv4Addr> = HashSet::new();
                    let mut subnet_ranges: Vec<(u32, u32, Option<Ipv4Addr>)> = Vec::new();
                    for raw in &raw_targets {
                        if let Ok((_, parsed)) = parse_and_normalize_scan_target(raw) {
                            match parsed {
                                ParsedScanTarget::Single(ip) => {
                                    if !local_ip_set.contains(&ip) {
                                        fast_unicast_ips.insert(ip);
                                    }
                                }
                                ParsedScanTarget::Range {
                                    start,
                                    end,
                                    directed_bcast,
                                } => {
                                    subnet_ranges.push((start, end, directed_bcast));
                                }
                            }
                        }
                    }

                    // 将当前已在线的跨网段（或 AP 隔离）设备也纳入 2s 快速单播保活，防止 8s TTL 过期闪断
                    {
                        let map = peers_for_tx.read().unwrap();
                        for p in map.values() {
                            if let Ok(ip) = p.ip.parse::<Ipv4Addr>() {
                                let in_local = local_subnets
                                    .iter()
                                    .any(|(net, mask)| (u32::from(ip) & *mask) == *net);
                                if (!in_local || p.is_cross_subnet) && !local_ip_set.contains(&ip) {
                                    fast_unicast_ips.insert(ip);
                                }
                            }
                        }
                    }

                    let Ok(probe_bytes) = serde_json::to_vec(&probe_pkt) else {
                        continue;
                    };

                    // 2) 每 2 秒对所有单机目标及已发现跨子网节点发送单播 Probe（兼容旧版被控端立即单播回复 Announce）
                    for ip in &fast_unicast_ips {
                        let target = SocketAddr::V4(SocketAddrV4::new(*ip, DISCOVERY_PORT));
                        let _ = udp_tx.send_to(&probe_bytes, target).await;
                    }

                    // 3) 启动/手动刷新/新增网段时立即扫描整个自定义网段，后台每 10 秒（5 个周期）低频复扫发现新开机设备
                    let should_sweep_ranges =
                        !subnet_ranges.is_empty() && (is_probe || tick_count % 5 == 1);
                    if should_sweep_ranges
                        && sweep_running
                            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                            .is_ok()
                    {
                        let udp_sweep = udp_tx.clone();
                        let sweep_bytes = Arc::new(probe_bytes);
                        let skip_ips = local_ip_set;
                        let already_probed = fast_unicast_ips;
                        let flag = sweep_running.clone();

                        tokio::spawn(async move {
                            let mut sent_in_batch = 0usize;
                            for (start, end, directed_bcast) in subnet_ranges {
                                if let Some(bcast_ip) = directed_bcast {
                                    let target = SocketAddr::V4(SocketAddrV4::new(
                                        bcast_ip,
                                        DISCOVERY_PORT,
                                    ));
                                    let _ = udp_sweep.send_to(&sweep_bytes, target).await;
                                }
                                for host_u32 in start..=end {
                                    let ip = Ipv4Addr::from(host_u32);
                                    if skip_ips.contains(&ip) || already_probed.contains(&ip) {
                                        continue;
                                    }
                                    let target =
                                        SocketAddr::V4(SocketAddrV4::new(ip, DISCOVERY_PORT));
                                    let _ = udp_sweep.send_to(&sweep_bytes, target).await;
                                    sent_in_batch += 1;
                                    if sent_in_batch >= 64 {
                                        sent_in_batch = 0;
                                        tokio::time::sleep(Duration::from_millis(2)).await;
                                    }
                                }
                            }
                            flag.store(false, Ordering::SeqCst);
                        });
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

            // 任务 3：接收局域网与跨子网其他设备广播/单播探测
            let mut buf = [0u8; 4096];
            loop {
                let (len, src_addr) = match udp.recv_from(&mut buf).await {
                    Ok(res) => res,
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {
                        continue;
                    }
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

                let (src_ip, is_cross_subnet) = match src_addr.ip() {
                    std::net::IpAddr::V4(v4) if !v4.is_unspecified() => {
                        (v4.to_string(), !is_ipv4_in_local_subnets(v4))
                    }
                    _ => {
                        let fallback = pkt.ips.first().cloned().unwrap_or_default();
                        let cross = fallback
                            .parse::<Ipv4Addr>()
                            .map(|v4| !is_ipv4_in_local_subnets(v4))
                            .unwrap_or(false);
                        (fallback, cross)
                    }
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
                    is_cross_subnet,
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

    pub fn has_peer_ip(&self, ip: &str) -> bool {
        let map = self.peers.read().unwrap();
        map.values()
            .any(|p| p.ip == ip || p.all_ips.iter().any(|candidate| candidate == ip))
    }

    pub fn list_peers(&self) -> Vec<PeerDevice> {
        let map = self.peers.read().unwrap();
        let mut v: Vec<PeerDevice> = map.values().cloned().collect();
        v.sort_by(|a, b| a.device_name.cmp(&b.device_name));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_and_normalize_scan_targets() {
        // 单机 IP 与带端口 IP
        let (norm, parsed) = parse_and_normalize_scan_target(" 192.168.5.248:41235 ").unwrap();
        assert_eq!(norm, "192.168.5.248");
        assert_eq!(parsed, ParsedScanTarget::Single(Ipv4Addr::new(192, 168, 5, 248)));

        // CIDR 非零主机位自动对齐网络地址
        let (norm, parsed) = parse_and_normalize_scan_target("192.168.5.248/24").unwrap();
        assert_eq!(norm, "192.168.5.0/24");
        assert!(target_covers_ip(&parsed, Ipv4Addr::new(192, 168, 5, 1)));
        assert!(target_covers_ip(&parsed, Ipv4Addr::new(192, 168, 5, 248)));
        assert!(!target_covers_ip(&parsed, Ipv4Addr::new(192, 168, 6, 1)));

        // 通配符与 1-254 全段自动归一为 /24
        let (norm_wc, _) = parse_and_normalize_scan_target("192.168.5.*").unwrap();
        assert_eq!(norm_wc, "192.168.5.0/24");
        let (norm_full_range, _) = parse_and_normalize_scan_target("192.168.5.1-254").unwrap();
        assert_eq!(norm_full_range, "192.168.5.0/24");

        // 自定义子区间
        let (norm_sub, parsed_sub) = parse_and_normalize_scan_target("10.0.8.20-50").unwrap();
        assert_eq!(norm_sub, "10.0.8.20-50");
        assert!(target_covers_ip(&parsed_sub, Ipv4Addr::new(10, 0, 8, 35)));
        assert!(!target_covers_ip(&parsed_sub, Ipv4Addr::new(10, 0, 8, 19)));

        // 去重与网段合并单机 IP
        let merged = normalize_scan_targets_list(&[
            "192.168.5.248".to_string(),
            "192.168.5.*".to_string(),
            "10.10.2.9".to_string(),
        ]);
        assert_eq!(merged, vec!["192.168.5.0/24", "10.10.2.9"]);

        // 拦截回环与过大网段
        assert!(parse_and_normalize_scan_target("127.0.0.1").is_err());
        assert!(parse_and_normalize_scan_target("10.0.0.0/16").is_err());
    }
}
