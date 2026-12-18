import React, { useEffect, useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Lock } from "lucide-react";
import {
  ActiveHostSessionInfo,
  LocalHostConfig,
  LocalStatusResponse,
  PeerDevice,
  SessionConnectedPayload,
  TransferProgressEvent,
} from "./types";
import { Dashboard } from "./components/Dashboard";
import { RemoteSession } from "./components/RemoteSession";
import { TransferDrawer } from "./components/TransferDrawer";

interface PinPromptState {
  ip: string;
  port: number;
  action: "remote" | "file";
}

export const App: React.FC = () => {
  const [config, setConfig] = useState<LocalHostConfig | null>(null);
  const [lanIps, setLanIps] = useState<string[]>([]);
  const [activeHostSessions, setActiveHostSessions] = useState<ActiveHostSessionInfo[]>([]);
  const [peers, setPeers] = useState<PeerDevice[]>([]);
  const [remoteSession, setRemoteSession] = useState<SessionConnectedPayload | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [toasts, setToasts] = useState<{ id: number; text: string }[]>([]);
  const [pinPrompt, setPinPrompt] = useState<PinPromptState | null>(null);
  const [promptPinValue, setPromptPinValue] = useState("");

  const pushToast = useCallback((text: string) => {
    const id = Date.now() + Math.random();
    setToasts((prev) => [...prev.slice(-3), { id, text }]);
    setTimeout(() => {
      setToasts((prev) => prev.filter((t) => t.id !== id));
    }, 3200);
  }, []);

  // 初始化读取本机状态与已发现设备
  useEffect(() => {
    const init = async () => {
      try {
        const status = await invoke<LocalStatusResponse>("get_local_status");
        setConfig(status.config);
        setLanIps(status.lan_ips);
        setActiveHostSessions(status.active_host_sessions);

        const list = await invoke<PeerDevice[]>("get_discovered_peers");
        setPeers(list);
      } catch (e) {
        pushToast(`加载本机状态失败: ${String(e)}`);
      }
    };
    init();

    const unPeers = listen<PeerDevice[]>("peers-updated", (ev) => {
      setPeers(ev.payload);
    });

    const unHostSess = listen<ActiveHostSessionInfo[]>("host-sessions-updated", (ev) => {
      setActiveHostSessions(ev.payload);
    });

    const unClosed = listen<string>("remote-session-closed", (ev) => {
      setRemoteSession(null);
      pushToast(ev.payload || "远控会话已结束");
    });

    const unTransfer = listen<TransferProgressEvent>("file-transfer-progress", (ev) => {
      setTransfers((prev) => {
        const idx = prev.findIndex((x) => x.transfer_id === ev.payload.transfer_id);
        if (idx >= 0) {
          const copy = [...prev];
          copy[idx] = ev.payload;
          return copy;
        }
        return [ev.payload, ...prev].slice(0, 15);
      });
    });

    const unAck = listen<{
      file_name: string;
      saved_path: string;
      success: boolean;
      error?: string;
    }>("remote-file-ack", (ev) => {
      if (ev.payload.success) {
        pushToast(`对方已接收文件：${ev.payload.file_name}`);
      } else {
        pushToast(`文件发送失败：${ev.payload.error || ev.payload.file_name}`);
      }
    });

    const unCfg = listen<LocalHostConfig>("local-config-updated", (ev) => {
      setConfig(ev.payload);
    });

    return () => {
      unPeers.then((f) => f());
      unHostSess.then((f) => f());
      unClosed.then((f) => f());
      unTransfer.then((f) => f());
      unAck.then((f) => f());
      unCfg.then((f) => f());
    };
  }, [pushToast]);

  const handleUpdateConfig = async (patch: Partial<LocalHostConfig>) => {
    if (!config) return;
    const merged = { ...config, ...patch };
    try {
      const updated = await invoke<LocalHostConfig>("update_local_config", {
        deviceName: merged.device_name,
        allowRemote: merged.allow_remote,
        pin: merged.pin,
        receiveDir: merged.receive_dir,
        syncClipboard: merged.sync_clipboard,
        closeAction: merged.close_action || "ask",
      });
      setConfig(updated);
    } catch (e) {
      pushToast(`更新配置失败: ${String(e)}`);
    }
  };

  const executeConnect = async (ip: string, port: number, pin: string) => {
    setConnecting(true);
    try {
      const payload = await invoke<SessionConnectedPayload>("connect_remote", {
        targetIp: ip,
        targetPort: port,
        pin,
      });
      setRemoteSession(payload);
    } catch (e) {
      pushToast(String(e));
    } finally {
      setConnecting(false);
    }
  };

  const executeStandaloneSend = async (ip: string, port: number, pin: string) => {
    try {
      const count = await invoke<number>("pick_and_send_files_standalone", {
        targetIp: ip,
        targetPort: port,
        pin,
      });
      if (count > 0) {
        pushToast(`开始向 ${ip} 传输 ${count} 个文件`);
      }
    } catch (e) {
      pushToast(String(e));
    }
  };

  const handleConnectPeer = (
    ip: string,
    port: number,
    requiresPin: boolean,
    presetPin?: string
  ) => {
    if (requiresPin && !presetPin) {
      setPromptPinValue("");
      setPinPrompt({ ip, port, action: "remote" });
      return;
    }
    executeConnect(ip, port, presetPin || "");
  };

  const handleSendFilePeer = (
    ip: string,
    port: number,
    requiresPin: boolean,
    presetPin?: string
  ) => {
    if (requiresPin && !presetPin) {
      setPromptPinValue("");
      setPinPrompt({ ip, port, action: "file" });
      return;
    }
    executeStandaloneSend(ip, port, presetPin || "");
  };

  const submitPinPrompt = () => {
    if (!pinPrompt) return;
    const { ip, port, action } = pinPrompt;
    const pin = promptPinValue.trim();
    setPinPrompt(null);
    if (action === "remote") {
      executeConnect(ip, port, pin);
    } else {
      executeStandaloneSend(ip, port, pin);
    }
  };

  const handleDisconnect = async () => {
    await invoke("disconnect_remote").catch(() => {});
    setRemoteSession(null);
  };

  const isLoopbackTarget = (ip: string) => {
    if (ip === "127.0.0.1" || ip === "localhost") return true;
    return lanIps.includes(ip) && config?.service_port === remoteSession?.target_port;
  };

  if (!config) {
    return (
      <div
        style={{
          height: "100%",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          color: "#94a3b8",
          fontSize: 14,
        }}
      >
        正在初始化局域网远控服务...
      </div>
    );
  }

  return (
    <>
      {remoteSession ? (
        <RemoteSession
          session={remoteSession}
          isLoopback={isLoopbackTarget(remoteSession.target_ip)}
          syncClipboard={config.sync_clipboard}
          onToggleClipboard={() =>
            handleUpdateConfig({ sync_clipboard: !config.sync_clipboard })
          }
          onDisconnect={handleDisconnect}
          onToast={pushToast}
        />
      ) : (
        <Dashboard
          config={config}
          lanIps={lanIps}
          activeHostSessions={activeHostSessions}
          peers={peers}
          connecting={connecting}
          onUpdateConfig={handleUpdateConfig}
          onConnectPeer={handleConnectPeer}
          onSendFilePeer={handleSendFilePeer}
          onToast={pushToast}
        />
      )}

      {/* 密码验证弹窗 */}
      {pinPrompt && (
        <div className="modal-backdrop" onClick={() => setPinPrompt(null)}>
          <div className="modal-card" onClick={(e) => e.stopPropagation()}>
            <div style={{ display: "flex", alignItems: "center", gap: 8, marginBottom: 12 }}>
              <Lock size={18} color="#fbbf24" />
              <span style={{ fontSize: 15, fontWeight: 600 }}>输入对方访问验证码</span>
            </div>
            <div style={{ fontSize: 12, color: "#94a3b8", marginBottom: 14 }}>
              目标设备 ({pinPrompt.ip}) 已开启密码保护，请输入对方界面上显示的访问验证码：
            </div>
            <input
              autoFocus
              className="text-input"
              style={{ width: "100%", marginBottom: 16 }}
              value={promptPinValue}
              onChange={(e) => setPromptPinValue(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && submitPinPrompt()}
              placeholder="请输入验证码"
            />
            <div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
              <button className="btn btn-ghost btn-sm" onClick={() => setPinPrompt(null)}>
                取消
              </button>
              <button className="btn btn-primary btn-sm" onClick={submitPinPrompt}>
                确认连接
              </button>
            </div>
          </div>
        </div>
      )}

      {/* 文件传输实时进度浮窗 */}
      <TransferDrawer transfers={transfers} onClear={() => setTransfers([])} />

      {/* 顶部轻提示栈 */}
      <div className="toast-stack">
        {toasts.map((t) => (
          <div className="toast-item" key={t.id}>
            {t.text}
          </div>
        ))}
      </div>
    </>
  );
};
