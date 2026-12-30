import React, { useEffect, useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Lock, Download, ExternalLink, Sparkles } from "lucide-react";
import {
  ActiveHostSessionInfo,
  LocalHostConfig,
  LocalStatusResponse,
  PeerDevice,
  SessionConnectedPayload,
  TransferProgressEvent,
  UpdateCheckInfo,
  UpdateProgressPayload,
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
  const [autostart, setAutostart] = useState(false);
  const [isAdmin, setIsAdmin] = useState(true);
  const [isWindows, setIsWindows] = useState(false);
  const [lanIps, setLanIps] = useState<string[]>([]);
  const [activeHostSessions, setActiveHostSessions] = useState<ActiveHostSessionInfo[]>([]);
  const [peers, setPeers] = useState<PeerDevice[]>([]);
  const [remoteSession, setRemoteSession] = useState<SessionConnectedPayload | null>(null);
  const [connecting, setConnecting] = useState(false);
  const [transfers, setTransfers] = useState<TransferProgressEvent[]>([]);
  const [toasts, setToasts] = useState<{ id: number; text: string }[]>([]);
  const [pinPrompt, setPinPrompt] = useState<PinPromptState | null>(null);
  const [promptPinValue, setPromptPinValue] = useState("");
  const [appVersion, setAppVersion] = useState<string>("");
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckInfo | null>(null);
  const [updateModalOpen, setUpdateModalOpen] = useState(false);
  const [installingUpdate, setInstallingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressPayload | null>(null);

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
        setAutostart(Boolean(status.autostart));
        setIsAdmin(status.is_admin ?? true);
        setIsWindows(Boolean(status.is_windows));
        setLanIps(status.lan_ips);
        setActiveHostSessions(status.active_host_sessions);

        const list = await invoke<PeerDevice[]>("get_discovered_peers");
        setPeers(list);

        const ver = await invoke<string>("get_app_version").catch(() => "");
        if (ver) setAppVersion(ver);
      } catch (e) {
        pushToast(`加载本机状态失败: ${String(e)}`);
      }
    };
    init();

    // 启动后延时 1.5s 静默后台检测新版本（纯内网断外网时超时静默跳过，不打扰使用）
    const silentTimer = window.setTimeout(async () => {
      try {
        const found = await invoke<UpdateCheckInfo | null>("check_app_update", {
          silent: true,
        });
        if (found) {
          setUpdateInfo(found);
          setUpdateModalOpen(true);
        }
      } catch {
        // 静默忽略
      }
    }, 1500);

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

    const unAutostart = listen<boolean>("autostart-updated", (ev) => {
      setAutostart(ev.payload);
    });

    const unUpdProg = listen<UpdateProgressPayload>("app-update-progress", (ev) => {
      setUpdateProgress(ev.payload);
    });

    const handleWindowFocus = () => {
      invoke<boolean>("get_autostart")
        .then((val) => setAutostart(Boolean(val)))
        .catch(() => {});
    };
    window.addEventListener("focus", handleWindowFocus);

    return () => {
      window.clearTimeout(silentTimer);
      window.removeEventListener("focus", handleWindowFocus);
      unPeers.then((f) => f());
      unHostSess.then((f) => f());
      unClosed.then((f) => f());
      unTransfer.then((f) => f());
      unAck.then((f) => f());
      unCfg.then((f) => f());
      unAutostart.then((f) => f());
      unUpdProg.then((f) => f());
    };
  }, [pushToast]);

  const handleManualCheckUpdate = useCallback(async () => {
    if (checkingUpdate || installingUpdate) return;
    setCheckingUpdate(true);
    try {
      const found = await invoke<UpdateCheckInfo | null>("check_app_update", {
        silent: false,
      });
      if (found) {
        setUpdateInfo(found);
        setUpdateModalOpen(true);
      } else {
        pushToast(`当前已是最新版本${appVersion ? ` (v${appVersion})` : ""}`);
      }
    } catch (e) {
      pushToast(String(e));
    } finally {
      setCheckingUpdate(false);
    }
  }, [checkingUpdate, installingUpdate, appVersion, pushToast]);

  useEffect(() => {
    const unTrayUpd = listen("tray-check-update", () => {
      handleManualCheckUpdate();
    });
    return () => {
      unTrayUpd.then((f) => f());
    };
  }, [handleManualCheckUpdate]);

  const handleInstallUpdate = async () => {
    if (!updateInfo || installingUpdate) return;
    setInstallingUpdate(true);
    setUpdateProgress({ downloaded_bytes: 0, total_bytes: null, phase: "downloading" });
    try {
      await invoke("install_app_update");
    } catch (e) {
      setInstallingUpdate(false);
      setUpdateProgress(null);
      pushToast(String(e));
    }
  };

  const handleOpenExternalUrl = async (url: string) => {
    try {
      await invoke("open_external_url", { url });
    } catch (e) {
      pushToast(String(e));
    }
  };

  const handleToggleAutostart = async (next: boolean) => {
    try {
      const actual = await invoke<boolean>("set_autostart", { enabled: next });
      setAutostart(actual);
      pushToast(actual ? "已开启开机自启动（启动后静默驻留托盘）" : "已关闭开机自启动");
    } catch (e) {
      pushToast(`设置开机自启动失败: ${String(e)}`);
    }
  };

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
        autoElevate: merged.auto_elevate ?? true,
      });
      setConfig(updated);
    } catch (e) {
      pushToast(`更新配置失败: ${String(e)}`);
    }
  };

  const handleRestartAsAdmin = async () => {
    try {
      await invoke("restart_as_admin");
    } catch (e) {
      pushToast(String(e));
    }
  };

  const handleAddScanTarget = async (target: string): Promise<boolean> => {
    try {
      const updated = await invoke<LocalHostConfig>("add_scan_target", { target });
      setConfig(updated);
      pushToast(`已添加跨网段探测目标，正在扫描在线设备...`);
      return true;
    } catch (e) {
      pushToast(String(e));
      return false;
    }
  };

  const handleRemoveScanTarget = async (target: string) => {
    try {
      const updated = await invoke<LocalHostConfig>("remove_scan_target", { target });
      setConfig(updated);
      pushToast(`已移除探测目标：${target}`);
    } catch (e) {
      pushToast(String(e));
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
          autostart={autostart}
          isAdmin={isAdmin}
          isWindows={isWindows}
          lanIps={lanIps}
          activeHostSessions={activeHostSessions}
          peers={peers}
          connecting={connecting}
          appVersion={appVersion}
          hasUpdateVersion={updateInfo?.version || null}
          checkingUpdate={checkingUpdate}
          onCheckUpdate={() => {
            if (updateInfo) {
              setUpdateModalOpen(true);
            } else {
              handleManualCheckUpdate();
            }
          }}
          onToggleAutostart={handleToggleAutostart}
          onRestartAsAdmin={handleRestartAsAdmin}
          onUpdateConfig={handleUpdateConfig}
          onAddScanTarget={handleAddScanTarget}
          onRemoveScanTarget={handleRemoveScanTarget}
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

      {/* 自动更新提示与实时下载安装进度弹窗 */}
      {updateModalOpen && updateInfo && (
        <div
          className="modal-backdrop"
          onClick={() => {
            if (!installingUpdate) setUpdateModalOpen(false);
          }}
        >
          <div
            className="modal-card"
            style={{ width: 420 }}
            onClick={(e) => e.stopPropagation()}
          >
            <div style={{ display: "flex", alignItems: "center", gap: 9, marginBottom: 10 }}>
              <Sparkles size={19} color="#38bdf8" />
              <span style={{ fontSize: 15.5, fontWeight: 600 }}>
                发现新版本 v{updateInfo.version}
              </span>
              <span
                style={{
                  marginLeft: "auto",
                  fontSize: 11.5,
                  color: "#94a3b8",
                  fontFamily: "Cascadia Code, Consolas, monospace",
                }}
              >
                当前 v{updateInfo.current_version}
              </span>
            </div>

            {updateInfo.notes.trim() ? (
              <div
                style={{
                  fontSize: 12.5,
                  color: "#cbd5e1",
                  background: "rgba(7, 11, 20, 0.65)",
                  border: "1px solid var(--border-subtle)",
                  borderRadius: 9,
                  padding: "10px 12px",
                  marginBottom: 14,
                  maxHeight: 150,
                  overflowY: "auto",
                  whiteSpace: "pre-wrap",
                  lineHeight: 1.6,
                }}
              >
                {updateInfo.notes.trim()}
              </div>
            ) : (
              <div style={{ fontSize: 12.5, color: "#94a3b8", marginBottom: 14, lineHeight: 1.6 }}>
                新版本已发布！点击下方按钮即可自动校验数字签名、完成下载覆盖并重启应用。
              </div>
            )}

            {installingUpdate && (
              <div style={{ marginBottom: 16 }}>
                <div
                  style={{
                    display: "flex",
                    justifyContent: "space-between",
                    fontSize: 12,
                    color: "#38bdf8",
                    marginBottom: 6,
                  }}
                >
                  <span>
                    {updateProgress?.phase === "installing"
                      ? "签名校验通过，正在安装并重启应用..."
                      : "正在下载更新包..."}
                  </span>
                  {updateProgress?.phase === "downloading" && (
                    <span style={{ fontFamily: "Cascadia Code, Consolas, monospace" }}>
                      {updateProgress.total_bytes && updateProgress.total_bytes > 0
                        ? `${Math.min(
                            100,
                            Math.round(
                              (updateProgress.downloaded_bytes / updateProgress.total_bytes) * 100
                            )
                          )}% (${(updateProgress.downloaded_bytes / 1048576).toFixed(1)} / ${(
                            updateProgress.total_bytes / 1048576
                          ).toFixed(1)} MB)`
                        : `${(updateProgress.downloaded_bytes / 1048576).toFixed(1)} MB`}
                    </span>
                  )}
                </div>
                <div className="progress-track" style={{ height: 6 }}>
                  <div
                    className="progress-fill"
                    style={{
                      width:
                        updateProgress?.phase === "installing"
                          ? "100%"
                          : updateProgress?.total_bytes && updateProgress.total_bytes > 0
                          ? `${Math.min(
                              100,
                              Math.round(
                                (updateProgress.downloaded_bytes / updateProgress.total_bytes) *
                                  100
                              )
                            )}%`
                          : "45%",
                    }}
                  />
                </div>
              </div>
            )}

            <div style={{ display: "flex", justifyContent: "flex-end", gap: 8, flexWrap: "wrap" }}>
              <button
                className="btn btn-ghost btn-sm"
                disabled={installingUpdate}
                onClick={() => setUpdateModalOpen(false)}
              >
                稍后更新
              </button>

              {updateInfo.portable_url && (
                <button
                  className="btn btn-ghost btn-sm"
                  disabled={installingUpdate}
                  onClick={() => handleOpenExternalUrl(updateInfo.portable_url!)}
                  title="当前为免安装便携运行环境，可点此直接下载新版绿色单文件 .exe"
                >
                  <ExternalLink size={13} />
                  <span>下载绿色单文件版</span>
                </button>
              )}

              <button
                className="btn btn-ghost btn-sm"
                disabled={installingUpdate}
                onClick={() => handleOpenExternalUrl(updateInfo.release_url)}
              >
                <ExternalLink size={13} />
                <span>前往下载页</span>
              </button>

              {updateInfo.can_auto_install && (
                <button
                  className="btn btn-primary btn-sm"
                  disabled={installingUpdate}
                  onClick={handleInstallUpdate}
                  title={
                    updateInfo.portable_url
                      ? "自动校验数字签名并原地替换当前便携单文件，不产生额外安装目录"
                      : undefined
                  }
                >
                  <Download size={13} />
                  <span>
                    {installingUpdate
                      ? "更新中..."
                      : updateInfo.portable_url
                      ? "立即原地更新并重启"
                      : "立即更新并重启"}
                  </span>
                </button>
              )}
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
