import React, { useEffect, useRef, useState, useCallback } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import {
  Maximize2,
  Minimize2,
  MousePointer,
  Eye,
  Upload,
  PhoneOff,
  Monitor,
  Command,
  Clipboard,
  Gauge,
} from "lucide-react";
import {
  MonitorDescriptor,
  QUALITY_PRESETS,
  SessionConnectedPayload,
  SessionStatsPayload,
} from "../types";

interface Props {
  session: SessionConnectedPayload;
  isLoopback: boolean;
  syncClipboard: boolean;
  onToggleClipboard: () => void;
  onDisconnect: () => void;
  onToast: (msg: string) => void;
}

const CURSOR_SHAPES: readonly string[] = [
  "default",
  "pointer",
  "text",
  "wait",
  "progress",
  "ew-resize",
  "ns-resize",
  "nwse-resize",
  "nesw-resize",
  "move",
  "not-allowed",
  "crosshair",
  "help",
];

function drawRemoteCursorOverlay(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number
) {
  ctx.save();
  ctx.translate(x, y);
  ctx.beginPath();
  ctx.moveTo(0, 0);
  ctx.lineTo(0, 17);
  ctx.lineTo(4.2, 13.2);
  ctx.lineTo(7.4, 20);
  ctx.lineTo(10, 18.8);
  ctx.lineTo(6.8, 12);
  ctx.lineTo(12, 12);
  ctx.closePath();
  ctx.fillStyle = "#ffffff";
  ctx.strokeStyle = "#000000";
  ctx.lineWidth = 1.6;
  ctx.lineJoin = "round";
  ctx.fill();
  ctx.stroke();
  ctx.restore();
}

export const RemoteSession: React.FC<Props> = ({
  session,
  isLoopback,
  syncClipboard,
  onToggleClipboard,
  onDisconnect,
  onToast,
}) => {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const containerRef = useRef<HTMLDivElement | null>(null);

  // 如果是本机 127.0.0.1 回环测试，默认先开启“仅观看模式”防止本机鼠标无限死循环，可一键切换
  const [controlEnabled, setControlEnabled] = useState(!isLoopback);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [monitors, setMonitors] = useState<MonitorDescriptor[]>(session.monitors);
  const [activeMonitor, setActiveMonitor] = useState<number>(session.active_monitor);
  const [presetId, setPresetId] = useState<string>("balanced");
  const [isDraggingFiles, setIsDraggingFiles] = useState(false);
  const [showComboMenu, setShowComboMenu] = useState(false);
  const [stats, setStats] = useState<SessionStatsPayload>({
    rtt_ms: 0,
    fps: 0,
    kbps: 0,
    width: session.monitors[0]?.width || 1920,
    height: session.monitors[0]?.height || 1080,
  });

  const controlRef = useRef(controlEnabled);
  controlRef.current = controlEnabled;
  const remoteCursorShapeRef = useRef<string>("default");

  useEffect(() => {
    const canvas = canvasRef.current;
    if (canvas) {
      canvas.style.cursor = controlEnabled ? remoteCursorShapeRef.current : "default";
    }
  }, [controlEnabled]);

  // 按视口比例等比撑满窗口（避免「极速 60帧」75% 传输分辨率在页面上显示缩小，同时保持 getBoundingClientRect 与画面 1:1 重合不产生鼠标偏移）
  const fitCanvasToViewport = useCallback(() => {
    const canvas = canvasRef.current;
    const container = containerRef.current;
    if (!canvas || !container) return;
    const cw = canvas.width || 16;
    const ch = canvas.height || 9;
    const vw = container.clientWidth;
    const vh = container.clientHeight;
    if (vw <= 0 || vh <= 0) return;
    const scale = Math.min(vw / cw, vh / ch);
    const targetW = `${Math.floor(cw * scale)}px`;
    const targetH = `${Math.floor(ch * scale)}px`;
    if (canvas.style.width !== targetW) {
      canvas.style.width = targetW;
    }
    if (canvas.style.height !== targetH) {
      canvas.style.height = targetH;
    }
  }, []);

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    fitCanvasToViewport();
    const ro = new ResizeObserver(() => {
      fitCanvasToViewport();
    });
    ro.observe(container);
    return () => {
      ro.disconnect();
    };
  }, [fitCanvasToViewport]);

  // 1. 高速二进制视频帧拉取与 Canvas 硬件解码渲染循环
  useEffect(() => {
    let alive = true;
    let lastSeq = 0;

    if (canvasRef.current) {
      const initW = session.monitors[0]?.width || 1920;
      const initH = session.monitors[0]?.height || 1080;
      if (canvasRef.current.width !== initW || canvasRef.current.height !== initH) {
        canvasRef.current.width = initW;
        canvasRef.current.height = initH;
      }
      fitCanvasToViewport();
    }

    const renderLoop = async () => {
      while (alive) {
        try {
          const buf = await invoke<ArrayBuffer>("wait_next_frame", { lastSeq });
          if (!alive) break;
          if (!buf || buf.byteLength <= 14) {
            continue;
          }

          const view = new DataView(buf);
          const width = view.getUint16(0, false);
          const height = view.getUint16(2, false);
          lastSeq = view.getUint32(4, false);
          const cursorXNorm = view.getUint16(8, false);
          const cursorYNorm = view.getUint16(10, false);
          const cursorShapeCode = view.getUint8(12);

          const nextCursorCss = CURSOR_SHAPES[cursorShapeCode] || "default";
          remoteCursorShapeRef.current = nextCursorCss;

          const jpegSlice = new Uint8Array(buf, 14);
          const blob = new Blob([jpegSlice], { type: "image/jpeg" });
          const bitmap = await createImageBitmap(blob);

          if (!alive) {
            bitmap.close();
            break;
          }

          const canvas = canvasRef.current;
          if (canvas) {
            const targetCursor = controlRef.current ? nextCursorCss : "default";
            if (canvas.style.cursor !== targetCursor) {
              canvas.style.cursor = targetCursor;
            }
            if (canvas.width !== width || canvas.height !== height) {
              canvas.width = width;
              canvas.height = height;
              fitCanvasToViewport();
            }
            const ctx = canvas.getContext("2d", { alpha: false });
            if (ctx) {
              ctx.drawImage(bitmap, 0, 0, width, height);
              // 仅观看模式下在画面上绘制远端光标位置；控制模式下直接使用零延迟本机硬件光标，避免双光标与十字重影
              if (!controlRef.current && cursorXNorm < 0xffff && cursorYNorm < 0xffff) {
                const cx = (cursorXNorm / 65535) * width;
                const cy = (cursorYNorm / 65535) * height;
                drawRemoteCursorOverlay(ctx, cx, cy);
              }
            }
          }
          bitmap.close();
        } catch {
          if (!alive) break;
          await new Promise((r) => setTimeout(r, 120));
        }
      }
    };

    renderLoop();
    return () => {
      alive = false;
    };
  }, [fitCanvasToViewport, session.monitors]);

  // 2. 监听实时 FPS / 延迟统计、多显示器变更及文件拖拽事件
  useEffect(() => {
    const unlistenStats = listen<SessionStatsPayload>("remote-session-stats", (ev) => {
      setStats(ev.payload);
    });

    const unlistenMons = listen<{ monitors: MonitorDescriptor[]; active_index: number }>(
      "remote-monitors-updated",
      (ev) => {
        setMonitors(ev.payload.monitors);
        setActiveMonitor(ev.payload.active_index);
      }
    );

    const win = getCurrentWebviewWindow();
    const unlistenDrop = win.onDragDropEvent(async (event) => {
      if (event.payload.type === "enter" || event.payload.type === "over") {
        setIsDraggingFiles(true);
      } else if (event.payload.type === "leave") {
        setIsDraggingFiles(false);
      } else if (event.payload.type === "drop") {
        setIsDraggingFiles(false);
        const paths = event.payload.paths;
        if (paths && paths.length > 0) {
          try {
            const count = await invoke<number>("send_dropped_files_in_session", { paths });
            if (count > 0) {
              onToast(`已开始向 ${session.host_name} 传输 ${count} 个文件`);
            }
          } catch (e) {
            onToast(`发送拖拽文件失败: ${String(e)}`);
          }
        }
      }
    });

    containerRef.current?.focus();

    return () => {
      unlistenStats.then((f) => f());
      unlistenMons.then((f) => f());
      unlistenDrop.then((f) => f());
      getCurrentWebviewWindow().setFullscreen(false).catch(() => {});
    };
  }, [session.host_name, onToast]);

  // 计算鼠标在 Canvas 实际画面内的 0..1 归一化坐标
  const computeNormCoords = (clientX: number, clientY: number): [number, number] | null => {
    const canvas = canvasRef.current;
    if (!canvas) return null;
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 1 || rect.height <= 1) return null;
    const x = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    const y = Math.max(0, Math.min(1, (clientY - rect.top) / rect.height));
    return [x, y];
  };

  // 使用 rAF 节流高频鼠标移动
  const pendingMoveRef = useRef<[number, number] | null>(null);
  const rafMoveRef = useRef<number | null>(null);

  const handleMouseMove = (e: React.MouseEvent) => {
    if (!controlRef.current) return;
    const coords = computeNormCoords(e.clientX, e.clientY);
    if (!coords) return;
    pendingMoveRef.current = coords;
    if (rafMoveRef.current === null) {
      rafMoveRef.current = requestAnimationFrame(() => {
        rafMoveRef.current = null;
        if (pendingMoveRef.current) {
          const [xNorm, yNorm] = pendingMoveRef.current;
          pendingMoveRef.current = null;
          invoke("send_mouse_move", { xNorm, yNorm }).catch(() => {});
        }
      });
    }
  };

  const mapButton = (btn: number): "left" | "right" | "middle" | null => {
    if (btn === 0) return "left";
    if (btn === 1) return "middle";
    if (btn === 2) return "right";
    return null;
  };

  const pressedKeysRef = useRef<Set<string>>(new Set());

  const releaseAllPressedKeys = useCallback(() => {
    if (pressedKeysRef.current.size === 0) return;
    const held = Array.from(pressedKeysRef.current);
    pressedKeysRef.current.clear();
    for (const code of held) {
      invoke("send_key_event", { code, down: false }).catch(() => {});
    }
  }, []);

  const reconcileModifiers = useCallback(
    (e: { ctrlKey: boolean; shiftKey: boolean; altKey: boolean; metaKey: boolean }) => {
      const checkRelease = (active: boolean, codes: string[]) => {
        if (!active) {
          for (const c of codes) {
            if (pressedKeysRef.current.has(c)) {
              pressedKeysRef.current.delete(c);
              invoke("send_key_event", { code: c, down: false }).catch(() => {});
            }
          }
        }
      };
      checkRelease(e.ctrlKey, ["ControlLeft", "ControlRight"]);
      checkRelease(e.shiftKey, ["ShiftLeft", "ShiftRight"]);
      checkRelease(e.altKey, ["AltLeft", "AltRight"]);
      checkRelease(e.metaKey, ["MetaLeft", "MetaRight", "OSLeft", "OSRight"]);
    },
    []
  );

  const handleMouseDown = (e: React.MouseEvent) => {
    containerRef.current?.focus();
    if (!controlRef.current) return;
    reconcileModifiers(e);
    const button = mapButton(e.button);
    const coords = computeNormCoords(e.clientX, e.clientY);
    if (!button || !coords) return;
    e.preventDefault();
    invoke("send_mouse_button", {
      button,
      down: true,
      xNorm: coords[0],
      yNorm: coords[1],
    }).catch(() => {});
  };

  const handleMouseUp = (e: React.MouseEvent) => {
    if (!controlRef.current) return;
    const button = mapButton(e.button);
    const coords = computeNormCoords(e.clientX, e.clientY);
    if (!button || !coords) return;
    e.preventDefault();
    invoke("send_mouse_button", {
      button,
      down: false,
      xNorm: coords[0],
      yNorm: coords[1],
    }).catch(() => {});
  };

  const handleWheel = (e: React.WheelEvent) => {
    if (!controlRef.current) return;
    const deltaY = e.deltaY === 0 ? 0 : e.deltaY > 0 ? -120 : 120;
    const deltaX = e.deltaX === 0 ? 0 : e.deltaX > 0 ? 120 : -120;
    if (deltaX !== 0 || deltaY !== 0) {
      invoke("send_mouse_wheel", { deltaX, deltaY }).catch(() => {});
    }
  };

  // 全局键盘监听（激活控制模式时接管键盘）
  const handleKeyDown = useCallback(
    (e: KeyboardEvent) => {
      if (!controlRef.current) return;
      if (document.querySelector(".modal-backdrop")) return;
      // 允许本机按 Ctrl+Alt+F 退出全屏应急快捷键
      if (e.ctrlKey && e.altKey && e.code === "KeyF") {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      reconcileModifiers(e);
      if (e.repeat) {
        // 修饰键忽略 repeat，字符/方向键允许自动连击
        if (
          e.code.startsWith("Control") ||
          e.code.startsWith("Shift") ||
          e.code.startsWith("Alt") ||
          e.code.startsWith("Meta")
        ) {
          return;
        }
      }
      pressedKeysRef.current.add(e.code);
      invoke("send_key_event", { code: e.code, down: true }).catch(() => {});
    },
    [reconcileModifiers]
  );

  const handleKeyUp = useCallback((e: KeyboardEvent) => {
    if (!controlRef.current) return;
    if (document.querySelector(".modal-backdrop")) return;
    e.preventDefault();
    e.stopPropagation();
    pressedKeysRef.current.delete(e.code);
    invoke("send_key_event", { code: e.code, down: false }).catch(() => {});
  }, []);

  useEffect(() => {
    if (!controlEnabled) {
      releaseAllPressedKeys();
    }
  }, [controlEnabled, releaseAllPressedKeys]);

  useEffect(() => {
    const handleBlur = () => {
      releaseAllPressedKeys();
    };
    const handleFocus = () => {
      // 从本机其他窗口复制完切回远控窗口时，立即把最新剪贴板推送给远端
      invoke("push_local_clipboard_now").catch(() => {});
    };
    const handleVisibility = () => {
      if (document.hidden) {
        releaseAllPressedKeys();
      }
    };

    window.addEventListener("keydown", handleKeyDown, { capture: true });
    window.addEventListener("keyup", handleKeyUp, { capture: true });
    window.addEventListener("blur", handleBlur);
    window.addEventListener("focus", handleFocus);
    document.addEventListener("visibilitychange", handleVisibility);
    return () => {
      window.removeEventListener("keydown", handleKeyDown, { capture: true });
      window.removeEventListener("keyup", handleKeyUp, { capture: true });
      window.removeEventListener("blur", handleBlur);
      window.removeEventListener("focus", handleFocus);
      document.removeEventListener("visibilitychange", handleVisibility);
    };
  }, [handleKeyDown, handleKeyUp, releaseAllPressedKeys]);

  const toggleFullscreen = async () => {
    const win = getCurrentWebviewWindow();
    const next = !isFullscreen;
    await win.setFullscreen(next);
    setIsFullscreen(next);
  };

  const handleSelectMonitor = async (idx: number) => {
    setActiveMonitor(idx);
    await invoke("select_remote_monitor", { index: idx });
  };

  const handleSelectPreset = async (id: string) => {
    setPresetId(id);
    const p = QUALITY_PRESETS.find((x) => x.id === id);
    if (p) {
      await invoke("set_remote_stream_config", {
        fps: p.fps,
        quality: p.quality,
        scalePercent: p.scale_percent,
      });
      onToast(`已切换画质为：${p.label}`);
    }
  };

  const handlePickFiles = async () => {
    try {
      const count = await invoke<number>("pick_and_send_files_in_session");
      if (count > 0) {
        onToast(`已开始发送 ${count} 个文件`);
      }
    } catch (e) {
      onToast(`发送文件失败: ${String(e)}`);
    }
  };

  const triggerCombo = async (combo: string, label: string) => {
    setShowComboMenu(false);
    await invoke("send_special_combo", { combo });
    onToast(`已向远程发送快捷键：${label}`);
  };

  const rateText = `${(stats.kbps / 1000).toFixed(1)} Mbps`;

  return (
    <div className="remote-stage">
      {/* 顶部悬浮控制栏 */}
      <div className="remote-toolbar">
        <div style={{ display: "flex", alignItems: "center", gap: 6, padding: "0 4px" }}>
          <span className="pulse-dot" />
          <span style={{ fontSize: 13, fontWeight: 600 }}>{session.host_name}</span>
          <span style={{ fontSize: 11, color: "#94a3b8" }}>({session.target_ip})</span>
        </div>

        <div className="stats-pill">
          <span className="stat-col stat-fps">{stats.fps} FPS</span>
          <span className="stat-sep">·</span>
          <span
            className="stat-col stat-rtt"
            style={{ color: stats.rtt_ms < 25 ? "#34d399" : "#fbbf24" }}
          >
            {stats.rtt_ms} ms
          </span>
          <span className="stat-sep">·</span>
          <span className="stat-col stat-rate">{rateText}</span>
        </div>

        <div className="toolbar-divider" />

        {monitors.length > 1 && (
          <select
            className="toolbar-select"
            value={activeMonitor}
            onChange={(e) => handleSelectMonitor(Number(e.target.value))}
            title="切换远程显示器"
          >
            {monitors.map((m) => (
              <option key={m.index} value={m.index}>
                {m.name}
              </option>
            ))}
          </select>
        )}

        <div style={{ display: "flex", alignItems: "center", gap: 4 }}>
          <Gauge size={13} color="#38bdf8" />
          <select
            className="toolbar-select"
            value={presetId}
            onChange={(e) => handleSelectPreset(e.target.value)}
            title="画质与帧率档位"
          >
            {QUALITY_PRESETS.map((p) => (
              <option key={p.id} value={p.id}>
                {p.label}
              </option>
            ))}
          </select>
        </div>

        <button
          className={`btn btn-sm ${controlEnabled ? "btn-primary" : "btn-ghost"}`}
          onClick={() => setControlEnabled(!controlEnabled)}
          title={controlEnabled ? "点击切换为仅观看画面" : "点击启用键鼠远程控制"}
        >
          {controlEnabled ? <MousePointer size={13} /> : <Eye size={13} />}
          <span>{controlEnabled ? "控制中" : "仅观看"}</span>
        </button>

        <button
          className={`btn btn-sm ${syncClipboard ? "btn-ghost" : "btn-ghost"}`}
          style={{
            borderColor: syncClipboard ? "rgba(56, 189, 248, 0.5)" : undefined,
            color: syncClipboard ? "#38bdf8" : "#94a3b8",
          }}
          onClick={onToggleClipboard}
          title="双向文本剪贴板同步开关"
        >
          <Clipboard size={13} />
          <span>{syncClipboard ? "剪贴板开" : "剪贴板关"}</span>
        </button>

        {/* 系统组合键快捷菜单 */}
        <div style={{ position: "relative" }}>
          <button
            className="btn btn-ghost btn-sm"
            onClick={() => setShowComboMenu(!showComboMenu)}
          >
            <Command size={13} />
            <span>系统按键</span>
          </button>
          {showComboMenu && (
            <div
              style={{
                position: "absolute",
                top: "calc(100% + 6px)",
                left: 0,
                background: "#0f172a",
                border: "1px solid var(--border-highlight)",
                borderRadius: 10,
                padding: 6,
                display: "flex",
                flexDirection: "column",
                gap: 4,
                minWidth: 165,
                boxShadow: "0 12px 28px rgba(0,0,0,0.6)",
                zIndex: 100,
              }}
            >
              <button
                className="btn btn-ghost btn-sm"
                style={{ justifyContent: "flex-start" }}
                onClick={() => triggerCombo("win_d", "显示桌面")}
              >
                <Monitor size={12} /> 显示桌面 (Win+D / F11)
              </button>
              <button
                className="btn btn-ghost btn-sm"
                style={{ justifyContent: "flex-start" }}
                onClick={() => triggerCombo("alt_tab", "切换窗口")}
              >
                切换窗口 (Alt/Cmd+Tab)
              </button>
              <button
                className="btn btn-ghost btn-sm"
                style={{ justifyContent: "flex-start" }}
                onClick={() => triggerCombo("task_mgr", "任务管理 / 强制退出")}
              >
                任务管理 / 强制退出
              </button>
              <button
                className="btn btn-ghost btn-sm"
                style={{ justifyContent: "flex-start" }}
                onClick={() => triggerCombo("explorer", "打开文件管理器")}
              >
                文件管理器 / Finder
              </button>
              <button
                className="btn btn-ghost btn-sm"
                style={{ justifyContent: "flex-start" }}
                onClick={() => triggerCombo("lock", "锁定屏幕")}
              >
                锁定屏幕 (Win+L / Ctrl+Cmd+Q)
              </button>
            </div>
          )}
        </div>

        <button
          className="btn btn-ghost btn-sm"
          onClick={handlePickFiles}
          title="也可直接将本地文件拖拽进窗口发送"
        >
          <Upload size={13} />
          <span>传文件</span>
        </button>

        <button className="btn btn-ghost btn-sm" onClick={toggleFullscreen}>
          {isFullscreen ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
        </button>

        <button className="btn btn-danger btn-sm" onClick={onDisconnect}>
          <PhoneOff size={13} />
          <span>断开</span>
        </button>
      </div>

      {/* 拖拽文件提示蒙层 */}
      {isDraggingFiles && (
        <div className="drop-overlay">
          <Upload size={44} color="#38bdf8" />
          <div style={{ fontSize: 18, fontWeight: 700 }}>松开鼠标即可发送文件到远程桌面</div>
          <div style={{ fontSize: 13, color: "#cbd5e1" }}>
            文件将高速直传至对方接收目录（默认在桌面）
          </div>
        </div>
      )}

      {/* 远程桌面渲染画布 */}
      <div
        ref={containerRef}
        tabIndex={0}
        className="canvas-viewport"
        onContextMenu={(e) => e.preventDefault()}
      >
        <canvas
          ref={canvasRef}
          className={`remote-canvas ${controlEnabled ? "controlling" : ""}`}
          onMouseMove={handleMouseMove}
          onMouseDown={handleMouseDown}
          onMouseUp={handleMouseUp}
          onWheel={handleWheel}
          onContextMenu={(e) => e.preventDefault()}
        />
      </div>
    </div>
  );
};
