import React, { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  Monitor,
  Wifi,
  Shield,
  FolderOpen,
  Copy,
  RefreshCw,
  Send,
  Play,
  Lock,
  Unlock,
  Dices,
  PowerOff,
  Laptop,
  ArrowRight,
  Sparkles,
  Radar,
  Plus,
  X,
  ShieldAlert,
  ShieldCheck,
} from "lucide-react";
import { ActiveHostSessionInfo, LocalHostConfig, PeerDevice } from "../types";

interface Props {
  config: LocalHostConfig;
  autostart: boolean;
  isAdmin: boolean;
  isWindows: boolean;
  lanIps: string[];
  activeHostSessions: ActiveHostSessionInfo[];
  peers: PeerDevice[];
  connecting: boolean;
  appVersion: string;
  hasUpdateVersion: string | null;
  checkingUpdate: boolean;
  onCheckUpdate: () => void;
  onToggleAutostart: (enabled: boolean) => Promise<void>;
  onRestartAsAdmin: () => Promise<void>;
  onUpdateConfig: (next: Partial<LocalHostConfig>) => Promise<void>;
  onAddScanTarget: (target: string) => Promise<boolean>;
  onRemoveScanTarget: (target: string) => Promise<void>;
  onConnectPeer: (ip: string, port: number, requiresPin: boolean, presetPin?: string) => void;
  onSendFilePeer: (ip: string, port: number, requiresPin: boolean, presetPin?: string) => void;
  onToast: (msg: string) => void;
}

export const Dashboard: React.FC<Props> = ({
  config,
  autostart,
  isAdmin,
  isWindows,
  lanIps,
  activeHostSessions,
  peers,
  connecting,
  appVersion,
  hasUpdateVersion,
  checkingUpdate,
  onCheckUpdate,
  onToggleAutostart,
  onRestartAsAdmin,
  onUpdateConfig,
  onAddScanTarget,
  onRemoveScanTarget,
  onConnectPeer,
  onSendFilePeer,
  onToast,
}) => {
  const [nameInput, setNameInput] = useState(config.device_name);
  const [pinInput, setPinInput] = useState(config.pin);
  const [manualAddr, setManualAddr] = useState("");
  const [manualPin, setManualPin] = useState("");
  const [scanTargetInput, setScanTargetInput] = useState("");
  const [addingTarget, setAddingTarget] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [togglingAutostart, setTogglingAutostart] = useState(false);

  const handleAutostartSwitch = async () => {
    if (togglingAutostart) return;
    setTogglingAutostart(true);
    try {
      await onToggleAutostart(!autostart);
    } finally {
      setTogglingAutostart(false);
    }
  };

  const handleRefreshPeers = async () => {
    setRefreshing(true);
    try {
      await invoke("refresh_discovery");
    } finally {
      setTimeout(() => setRefreshing(false), 600);
    }
  };

  const handleSaveName = async () => {
    if (!nameInput.trim()) return;
    await onUpdateConfig({ device_name: nameInput.trim() });
    onToast("本机显示名称已更新");
  };

  const handleSavePin = async (nextPin: string) => {
    setPinInput(nextPin);
    await onUpdateConfig({ pin: nextPin });
    onToast(nextPin.trim() ? "访问验证码已启用" : "已切换为局域网免密直连");
  };

  const handleRandomPin = () => {
    const code = Math.floor(1000 + Math.random() * 9000).toString();
    handleSavePin(code);
  };

  const handlePickDir = async () => {
    const picked = await invoke<string | null>("pick_receive_dir");
    if (picked) {
      await onUpdateConfig({ receive_dir: picked });
      onToast("文件接收目录已更新");
    }
  };

  const handleSubmitScanTarget = async () => {
    const raw = scanTargetInput.trim();
    if (!raw || addingTarget) return;
    setAddingTarget(true);
    try {
      const ok = await onAddScanTarget(raw);
      if (ok) {
        setScanTargetInput("");
      }
    } finally {
      setAddingTarget(false);
    }
  };

  const parseManualTarget = (): { ip: string; port: number } | null => {
    const raw = manualAddr.trim();
    if (!raw) {
      onToast("请输入目标电脑的局域网 IP 地址");
      return null;
    }
    if (raw.includes("/") || raw.includes("*") || /^\d+\.\d+\.\d+\.\d+-\d+$/.test(raw)) {
      onAddScanTarget(raw).then((ok) => {
        if (ok) setManualAddr("");
      });
      return null;
    }
    const parts = raw.split(":");
    const ip = parts[0].trim();
    const port = parts[1] ? parseInt(parts[1].trim(), 10) || 41235 : 41235;
    return { ip, port };
  };

  const copyIp = (ip: string) => {
    const full = config.service_port === 41235 ? ip : `${ip}:${config.service_port}`;
    navigator.clipboard?.writeText(full);
    onToast(`已复制本机地址: ${full}`);
  };

  return (
    <div className="app-shell">
      {/* Top Bar */}
      <header className="topbar">
        <div className="brand">
          <img src="/logo.png" alt="LAN Desk" className="brand-logo-img" draggable={false} />
          <div>
            <div className="brand-title">LAN Desk</div>
            <div className="brand-sub">纯局域网点对点高速远程桌面 · 不经外网服务器</div>
          </div>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
          <button
            className={`btn btn-sm ${hasUpdateVersion ? "btn-primary" : "btn-ghost"}`}
            style={{ borderRadius: 999, padding: "5px 12px", fontSize: 12 }}
            onClick={onCheckUpdate}
            disabled={checkingUpdate}
            title="点击检查 GitHub Releases 最新版本"
          >
            {hasUpdateVersion ? (
              <>
                <Sparkles size={13} />
                <span>有新版本 v{hasUpdateVersion}</span>
              </>
            ) : (
              <>
                <RefreshCw size={12} className={checkingUpdate ? "spin" : ""} />
                <span>{appVersion ? `v${appVersion} · ` : ""}检查更新</span>
              </>
            )}
          </button>

          <div className="lan-badge">
            <span className="pulse-dot" />
            <span>局域网服务就绪 · 端口 {config.service_port}</span>
          </div>
        </div>
      </header>

      {/* Main Two-Column Content */}
      <main className="dashboard-grid">
        {/* Left Panel: Local Host Settings */}
        <section className="panel">
          <div className="panel-header">
            <div className="panel-title">
              <Shield size={17} color="#38bdf8" />
              <span>本机状态与被控设置</span>
            </div>
            {isWindows && isAdmin && (
              <span
                className="tag tag-green"
                title="已具备 Windows 管理员高完整性权限，支持被远控时无缝操控组策略、任务管理器与安装程序"
              >
                <ShieldCheck size={12} />
                管理员权限
              </span>
            )}
          </div>

          {isWindows && !isAdmin && config.allow_remote && (
            <div className="admin-elevate-banner">
              <div style={{ display: "flex", gap: 9, alignItems: "flex-start" }}>
                <ShieldAlert size={17} color="#fbbf24" style={{ flexShrink: 0, marginTop: 2 }} />
                <div style={{ fontSize: 12, lineHeight: 1.5, color: "#e2e8f0" }}>
                  <div style={{ fontWeight: 600, color: "#fbbf24", marginBottom: 2 }}>
                    当前未以管理员权限运行
                  </div>
                  <div>
                    被远控期间若打开「组策略 / 任务管理器 / 驱动安装程序」等高权限窗口，键鼠将被系统拦截卡住。
                  </div>
                </div>
              </div>
              <button
                className="btn btn-primary btn-sm"
                style={{ alignSelf: "flex-end" }}
                onClick={onRestartAsAdmin}
              >
                <ShieldCheck size={13} />
                <span>以管理员身份重启</span>
              </button>
            </div>
          )}

          {activeHostSessions.map((sess) => (
            <div className="incoming-alert" key={sess.session_id}>
              <div style={{ fontSize: 12 }}>
                <div style={{ fontWeight: 600, color: "#fbbf24" }}>
                  {sess.mode === "remote_desktop" ? "正在被远控中" : "正在接收文件"}
                </div>
                <div style={{ color: "#cbd5e1", marginTop: 2 }}>
                  来自 {sess.client_name} ({sess.client_ip})
                </div>
              </div>
              <button
                className="btn btn-danger btn-sm"
                onClick={() => invoke("kick_host_session", { sessionId: sess.session_id })}
              >
                <PowerOff size={13} />
                断开
              </button>
            </div>
          ))}

          <div className="local-hero">
            <div style={{ fontSize: 12, color: "#94a3b8" }}>本机局域网 IP（点击可复制）</div>
            <div className="ip-list">
              {lanIps.length > 0 ? (
                lanIps.map((ip) => (
                  <button key={ip} className="ip-chip" onClick={() => copyIp(ip)}>
                    <span>
                      {ip}
                      {config.service_port !== 41235 ? `:${config.service_port}` : ""}
                    </span>
                    <Copy size={12} />
                  </button>
                ))
              ) : (
                <span style={{ fontSize: 12, color: "#f59e0b" }}>
                  未检测到局域网网卡，可使用 127.0.0.1 回环测试
                </span>
              )}
            </div>
          </div>

          <div className="field-group">
            <label className="field-label">本机设备名称（在局域网列表中展示）</label>
            <div className="input-row">
              <input
                className="text-input"
                value={nameInput}
                onChange={(e) => setNameInput(e.target.value)}
                onKeyDown={(e) => e.key === "Enter" && handleSaveName()}
                placeholder="例如：书房台式机"
              />
              <button
                className="btn btn-ghost btn-sm"
                onClick={handleSaveName}
                disabled={nameInput.trim() === config.device_name}
              >
                保存
              </button>
            </div>
          </div>

          <div className="switch-row">
            <div className="switch-info">
              <span className="switch-title">允许被局域网设备远控</span>
              <span className="switch-desc">关闭后其他电脑将无法连接或向本机传文件</span>
            </div>
            <button
              className={`toggle-btn ${config.allow_remote ? "on" : ""}`}
              onClick={() => onUpdateConfig({ allow_remote: !config.allow_remote })}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          {isWindows && (
            <div className="switch-row">
              <div className="switch-info">
                <span className="switch-title">启动时自动请求管理员权限</span>
                <span className="switch-desc">
                  解除 Windows 对组策略、任务管理器及安装程序的远控拦截
                </span>
              </div>
              <button
                className={`toggle-btn ${(config.auto_elevate ?? true) ? "on" : ""}`}
                onClick={() =>
                  onUpdateConfig({ auto_elevate: !(config.auto_elevate ?? true) })
                }
              >
                <span className="toggle-knob" />
              </button>
            </div>
          )}

          <div className="switch-row">
            <div className="switch-info">
              <span className="switch-title">开机自动启动</span>
              <span className="switch-desc">登录系统后静默驻留托盘，随时响应局域网连接</span>
            </div>
            <button
              className={`toggle-btn ${autostart ? "on" : ""}`}
              disabled={togglingAutostart}
              onClick={handleAutostartSwitch}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="switch-row">
            <div className="switch-info">
              <span className="switch-title">双向同步文本剪贴板</span>
              <span className="switch-desc">远控期间复制文字自动在两台电脑间同步</span>
            </div>
            <button
              className={`toggle-btn ${config.sync_clipboard ? "on" : ""}`}
              onClick={() => onUpdateConfig({ sync_clipboard: !config.sync_clipboard })}
            >
              <span className="toggle-knob" />
            </button>
          </div>

          <div className="switch-row">
            <div className="switch-info">
              <span className="switch-title">点击关闭按钮时</span>
              <span className="switch-desc">可随时更改或重置弹窗「记住我的选择」</span>
            </div>
            <select
              className="text-input"
              style={{ flex: "none", width: 126, padding: "5px 8px", fontSize: 12 }}
              value={config.close_action || "ask"}
              onChange={(e) =>
                onUpdateConfig({
                  close_action: e.target.value as "ask" | "minimize" | "exit",
                })
              }
            >
              <option value="ask">每次弹窗询问</option>
              <option value="minimize">最小化到托盘</option>
              <option value="exit">直接退出程序</option>
            </select>
          </div>

          <div className="field-group" style={{ marginTop: 4 }}>
            <label className="field-label">
              访问验证码（留空则为局域网免密秒连）
            </label>
            <div className="input-row">
              <input
                className="text-input"
                value={pinInput}
                onChange={(e) => setPinInput(e.target.value)}
                onBlur={() => {
                  if (pinInput !== config.pin) handleSavePin(pinInput);
                }}
                onKeyDown={(e) => e.key === "Enter" && handleSavePin(pinInput)}
                placeholder="留空免密，或输入 4~8 位密码"
                maxLength={12}
              />
              <button
                className="btn btn-ghost btn-sm"
                onClick={handleRandomPin}
                title="随机生成4位验证码"
              >
                <Dices size={14} />
                随机码
              </button>
              {config.pin && (
                <button
                  className="btn btn-ghost btn-sm"
                  onClick={() => handleSavePin("")}
                  title="清除验证码恢复免密"
                >
                  免密
                </button>
              )}
            </div>
          </div>

          <div className="field-group" style={{ marginBottom: 0 }}>
            <label className="field-label">接收文件保存目录</label>
            <div
              style={{
                fontSize: 12,
                color: "#cbd5e1",
                background: "rgba(10, 16, 30, 0.6)",
                border: "1px solid var(--border-subtle)",
                borderRadius: 8,
                padding: "7px 10px",
                marginBottom: 8,
                whiteSpace: "nowrap",
                overflow: "hidden",
                textOverflow: "ellipsis",
              }}
              title={config.receive_dir}
            >
              {config.receive_dir}
            </div>
            <div className="input-row">
              <button className="btn btn-ghost btn-sm" style={{ flex: 1 }} onClick={handlePickDir}>
                更改目录
              </button>
              <button
                className="btn btn-ghost btn-sm"
                style={{ flex: 1 }}
                onClick={() => invoke("open_receive_dir")}
              >
                <FolderOpen size={13} />
                打开接收目录
              </button>
            </div>
          </div>
        </section>

        {/* Right Panel: Discovered LAN Devices & Manual Connect */}
        <section className="panel">
          <div className="panel-header">
            <div className="panel-title">
              <Wifi size={17} color="#38bdf8" />
              <span>局域网在线设备 ({peers.length})</span>
            </div>
            <button className="btn btn-ghost btn-sm" onClick={handleRefreshPeers}>
              <RefreshCw size={13} className={refreshing ? "spin" : ""} />
              刷新扫描
            </button>
          </div>

          <div className="peers-scroll">
            {peers.length > 0 ? (
              <div className="peers-grid">
                {peers.map((peer) => (
                  <div className="peer-card" key={peer.device_id}>
                    <div className="peer-top">
                      <div style={{ display: "flex", gap: 11, minWidth: 0, flex: 1 }}>
                        <div className="peer-icon-wrap">
                          <Laptop size={20} />
                        </div>
                        <div className="peer-meta">
                          <div className="peer-name" title={peer.device_name}>
                            {peer.device_name}
                          </div>
                          <div className="peer-ip-row">
                            <span className="peer-ip">
                              {peer.ip}
                              {peer.service_port !== 41235 ? `:${peer.service_port}` : ""}
                            </span>
                            {peer.is_cross_subnet && (
                              <span className="cross-subnet-pill" title="跨子网单播探测发现">
                                跨网段
                              </span>
                            )}
                          </div>
                        </div>
                      </div>

                      {!peer.allow_remote ? (
                        <span className="tag tag-gray">已禁连</span>
                      ) : peer.requires_pin ? (
                        <span className="tag tag-amber">
                          <Lock size={11} /> 需验证码
                        </span>
                      ) : (
                        <span className="tag tag-green">
                          <Unlock size={11} /> 免密直连
                        </span>
                      )}
                    </div>

                    <div className="peer-actions">
                      <button
                        className="btn btn-primary btn-sm"
                        disabled={!peer.allow_remote || connecting}
                        onClick={() =>
                          onConnectPeer(peer.ip, peer.service_port, peer.requires_pin)
                        }
                      >
                        <Play size={13} />
                        一键远控
                      </button>
                      <button
                        className="btn btn-ghost btn-sm"
                        disabled={!peer.allow_remote || connecting}
                        onClick={() =>
                          onSendFilePeer(peer.ip, peer.service_port, peer.requires_pin)
                        }
                      >
                        <Send size={13} />
                        发文件
                      </button>
                    </div>
                  </div>
                ))}
              </div>
            ) : (
              <div className="empty-peers">
                <Laptop size={34} color="#38bdf8" style={{ opacity: 0.75 }} />
                <div style={{ fontSize: 14, fontWeight: 600, color: "#e2e8f0" }}>
                  暂未发现在线的其他局域网电脑
                </div>
                <div style={{ fontSize: 12, maxWidth: 440, lineHeight: 1.6 }}>
                  请在同一局域网的另一台电脑（Windows / macOS / Linux）上启动 <b>LAN Desk</b>，同子网设备会在 2 秒内自动出现在此处；若跨路由器子网或开启了 AP 隔离，可在下方<b>添加跨子网网段</b>（如 <code>192.168.5.0/24</code>）或手动输入 IP 直连（直连成功后将自动记忆）。
                </div>
                <button
                  className="btn btn-ghost btn-sm"
                  style={{ marginTop: 6 }}
                  disabled={connecting || !config.allow_remote}
                  onClick={() =>
                    onConnectPeer("127.0.0.1", config.service_port, !!config.pin, config.pin)
                  }
                >
                  <Monitor size={13} />
                  本机回环画面自测 (127.0.0.1)
                </button>
              </div>
            )}
          </div>

          {/* Cross-Subnet Discovery & Remembered Nodes */}
          <div className="cross-subnet-box">
            <label className="field-label" style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <Radar size={13} color="#38bdf8" />
              <span>跨网段自动发现（添加子网或目标 IP 穿透三层路由扫描；手动直连成功后也会自动记忆）</span>
            </label>
            <div className="input-row">
              <input
                className="text-input"
                value={scanTargetInput}
                onChange={(e) => setScanTargetInput(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    handleSubmitScanTarget();
                  }
                }}
                placeholder="输入跨子网网段（如 192.168.5.0/24、192.168.5.*）或单机 IP"
              />
              <button
                className="btn btn-ghost"
                disabled={addingTarget || !scanTargetInput.trim()}
                onClick={handleSubmitScanTarget}
              >
                <Plus size={14} />
                <span>添加探测</span>
              </button>
            </div>

            {config.scan_targets && config.scan_targets.length > 0 && (
              <div className="scan-targets-list">
                {config.scan_targets.map((target) => {
                  const isSubnet = target.includes("/") || target.includes("-");
                  return (
                    <span className="scan-target-chip" key={target}>
                      <span className={`scan-target-kind ${isSubnet ? "is-subnet" : "is-host"}`}>
                        {isSubnet ? "网段" : "节点"}
                      </span>
                      <span>{target}</span>
                      <button
                        className="scan-target-remove"
                        onClick={() => onRemoveScanTarget(target)}
                        title={`移除探测目标 ${target}`}
                      >
                        <X size={12} />
                      </button>
                    </span>
                  );
                })}
              </div>
            )}
          </div>

          {/* Manual IP Direct Connect */}
          <div className="manual-connect-box">
            <label className="field-label">手动输入局域网 IP 直连（支持跨子网 / VLAN）</label>
            <div className="input-row">
              <input
                className="text-input"
                style={{ flex: 2 }}
                value={manualAddr}
                onChange={(e) => setManualAddr(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") {
                    const t = parseManualTarget();
                    if (t) onConnectPeer(t.ip, t.port, false, manualPin);
                  }
                }}
                placeholder="输入对方 IP，如 192.168.1.108（可选 :端口）"
              />
              <input
                className="text-input"
                style={{ flex: 1, maxWidth: 135 }}
                value={manualPin}
                onChange={(e) => setManualPin(e.target.value)}
                placeholder="验证码(选填)"
              />
              <button
                className="btn btn-primary"
                disabled={connecting}
                onClick={() => {
                  const t = parseManualTarget();
                  if (t) onConnectPeer(t.ip, t.port, false, manualPin);
                }}
              >
                <span>远控连接</span>
                <ArrowRight size={14} />
              </button>
              <button
                className="btn btn-ghost"
                disabled={connecting}
                onClick={() => {
                  const t = parseManualTarget();
                  if (t) onSendFilePeer(t.ip, t.port, false, manualPin);
                }}
                title="直接选择文件发送给该 IP"
              >
                <Send size={14} />
              </button>
            </div>
          </div>
        </section>
      </main>
    </div>
  );
};
