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
  ChevronUp,
  Pin,
  GripVertical,
  ShieldAlert,
  RefreshCw,
  WifiOff,
} from "lucide-react";
import {
  MonitorDescriptor,
  QUALITY_PRESETS,
  RemoteHostStatusPayload,
  RemoteLinkStatePayload,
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
  // 默认完全隐藏不遮挡画面顶部，仅当鼠标移动触顶时滑出显示
  const [toolbarCollapsed, setToolbarCollapsed] = useState(true);
  const [toolbarPinned, setToolbarPinned] = useState(false);
  const [stats, setStats] = useState<SessionStatsPayload>({
    rtt_ms: 0,
    fps: 0,
    kbps: 0,
    width: session.monitors[0]?.width || 1920,
    height: session.monitors[0]?.height || 1080,
  });
  const [hostIsAdmin, setHostIsAdmin] = useState<boolean>(session.host_is_admin ?? true);
  const [hostStatus, setHostStatus] = useState<RemoteHostStatusPayload>({
    code: "ok",
    message: "",
    can_elevate: false,
    host_is_admin: session.host_is_admin ?? true,
  });
  const [linkState, setLinkState] = useState<RemoteLinkStatePayload>({
    state: "ok",
    message: "",
    attempt: 0,
    max_attempts: 0,
  });
  const [requestingElevate, setRequestingElevate] = useState(false);

  const toolbarAnchorRef = useRef<HTMLDivElement | null>(null);
  const toolbarWrapRef = useRef<HTMLDivElement | null>(null);
  const toolbarLeftPxRef = useRef<number | null>(null);
  const isFullscreenRef = useRef(false);
  const topTitlebarGraceRef = useRef(false);
  const lastMousePosRef = useRef<{ x: number; y: number; insideViewport: boolean }>({
    x: -1,
    y: -1,
    insideViewport: false,
  });
  const selectFocusedRef = useRef(false);
  const isDraggingBarRef = useRef(false);
  const suppressTopTriggerRef = useRef(false);
  const revealDwellTimerRef = useRef<number | null>(null);
  const collapseTimerRef = useRef<number | null>(null);
  const bottomTaskbarTimerRef = useRef<number | null>(null);
  const suppressBottomTriggerRef = useRef(false);

  const clearBottomTaskbarTimer = useCallback(() => {
    if (bottomTaskbarTimerRef.current !== null) {
      window.clearTimeout(bottomTaskbarTimerRef.current);
      bottomTaskbarTimerRef.current = null;
    }
  }, []);

  // 实时同步窗口真实全屏状态（兼容系统快捷键或窗口尺寸切换）
  useEffect(() => {
    const win = getCurrentWebviewWindow();
    let active = true;
    const syncFullscreen = () => {
      win
        .isFullscreen()
        .then((fs) => {
          if (active) {
            isFullscreenRef.current = fs;
            setIsFullscreen(fs);
          }
        })
        .catch(() => {});
    };
    syncFullscreen();
    window.addEventListener("resize", syncFullscreen);
    return () => {
      active = false;
      window.removeEventListener("resize", syncFullscreen);
    };
  }, []);

  const clearRevealTimer = useCallback(() => {
    if (revealDwellTimerRef.current !== null) {
      window.clearTimeout(revealDwellTimerRef.current);
      revealDwellTimerRef.current = null;
    }
  }, []);

  const clearCollapseTimer = useCallback(() => {
    if (collapseTimerRef.current !== null) {
      window.clearTimeout(collapseTimerRef.current);
      collapseTimerRef.current = null;
    }
  }, []);

  const clearToolbarTimers = useCallback(() => {
    clearRevealTimer();
    clearCollapseTimer();
    clearBottomTaskbarTimer();
  }, [clearRevealTimer, clearCollapseTimer, clearBottomTaskbarTimer]);

  // 判断当前鼠标是否处于已展开工具栏的保护区内（从顶边 y=0 一直覆盖到工具栏下沿 +16px，消除顶边空隙导致的反复收起/弹出）
  const isPointerInExpandedZone = useCallback(() => {
    const pos = lastMousePosRef.current;
    if (!pos.insideViewport) return false;
    const wrap = toolbarWrapRef.current;
    if (!wrap) return pos.y <= 58;
    const rect = wrap.getBoundingClientRect();
    if (rect.width <= 0) return pos.y <= 58;
    return (
      pos.y >= 0 &&
      pos.y <= Math.max(58, rect.bottom + 16) &&
      pos.x >= rect.left - 28 &&
      pos.x <= rect.right + 28
    );
  }, []);

  const isInTriggerBandX = useCallback((clientX: number) => {
    const wrap = toolbarWrapRef.current;
    const barW = wrap && wrap.offsetWidth > 0 ? wrap.offsetWidth : 0;
    const center =
      toolbarLeftPxRef.current !== null && barW > 0
        ? toolbarLeftPxRef.current + barW / 2
        : window.innerWidth / 2;
    const halfBand =
      barW > 0 ? barW / 2 + 32 : Math.min(460, Math.max(260, window.innerWidth * 0.36));
    return Math.abs(clientX - center) <= halfBand;
  }, []);

  const scheduleToolbarCollapse = useCallback(
    (delayMs = 320) => {
      if (
        toolbarPinned ||
        selectFocusedRef.current ||
        showComboMenu ||
        isDraggingBarRef.current ||
        isPointerInExpandedZone()
      ) {
        clearCollapseTimer();
        return;
      }
      if (collapseTimerRef.current !== null) {
        return;
      }
      collapseTimerRef.current = window.setTimeout(() => {
        collapseTimerRef.current = null;
        topTitlebarGraceRef.current = false;
        if (
          !toolbarPinned &&
          !selectFocusedRef.current &&
          !showComboMenu &&
          !isDraggingBarRef.current &&
          !isPointerInExpandedZone()
        ) {
          setToolbarCollapsed(true);
        }
      }, delayMs);
    },
    [toolbarPinned, showComboMenu, isPointerInExpandedZone, clearCollapseTimer]
  );

  // 触顶悬停唤出 + 离开保护区收起状态机：
  // - 全屏模式下有显示器物理顶边阻挡，使用 6px 顶边 + 180ms 驻留防误触；
  // - 非全屏窗口模式下无物理顶边阻挡，放宽至顶部 24px 感应带 + 90ms 轻快唤出，
  //   且鼠标向上自然划入窗口原生标题栏时直接唤出并给予宽裕停留时间，无需在几像素缝隙内“悬空瞄准”。
  useEffect(() => {
    const onWindowMouseMove = (e: MouseEvent) => {
      lastMousePosRef.current = {
        x: e.clientX,
        y: e.clientY,
        insideViewport: true,
      };

      if (e.clientY > 68 && suppressTopTriggerRef.current) {
        suppressTopTriggerRef.current = false;
      }

      const isFs = isFullscreenRef.current;
      const enterMaxY = isFs ? 6 : 24;
      const stayMaxY = isFs ? 10 : 32;
      const dwellMs = isFs ? 180 : 90;

      // 全屏模式下：鼠标贴紧屏幕最底边 2px 并蓄意驻留 300ms 才唤出本机系统任务栏，
      // 避免在点击远端底部 macOS 程序坞 (Dock) 或远端任务栏图标时误触发本机任务栏置顶造成 DWM 合成闪烁
      if (e.clientY < window.innerHeight - 72 && suppressBottomTriggerRef.current) {
        suppressBottomTriggerRef.current = false;
      }

      if (
        isFs &&
        !suppressBottomTriggerRef.current &&
        e.buttons === 0 &&
        e.clientY >= window.innerHeight - 2
      ) {
        if (bottomTaskbarTimerRef.current === null) {
          bottomTaskbarTimerRef.current = window.setTimeout(() => {
            bottomTaskbarTimerRef.current = null;
            const cur = lastMousePosRef.current;
            if (
              isFullscreenRef.current &&
              !suppressBottomTriggerRef.current &&
              cur.insideViewport &&
              cur.y >= window.innerHeight - 4
            ) {
              invoke("set_local_taskbar_visible", { visible: true }).catch(() => {});
            }
          }, 300);
        }
      } else if (!isFs || e.clientY < window.innerHeight - 4 || e.buttons !== 0) {
        clearBottomTaskbarTimer();
      }

      if (toolbarCollapsed) {
        if (
          !suppressTopTriggerRef.current &&
          e.buttons === 0 &&
          e.clientY <= enterMaxY &&
          isInTriggerBandX(e.clientX)
        ) {
          if (revealDwellTimerRef.current === null) {
            revealDwellTimerRef.current = window.setTimeout(() => {
              revealDwellTimerRef.current = null;
              const cur = lastMousePosRef.current;
              const curStayMaxY = isFullscreenRef.current ? 10 : 32;
              if (cur.insideViewport && cur.y <= curStayMaxY && isInTriggerBandX(cur.x)) {
                setToolbarCollapsed(false);
              }
            }, dwellMs);
          }
        } else if (e.clientY > stayMaxY || !isInTriggerBandX(e.clientX) || e.buttons !== 0) {
          clearRevealTimer();
        }
      } else {
        // 鼠标从标题栏移回视口：若进入工具栏保护区则取消收起计时保持常亮，否则按常规延时收起
        if (topTitlebarGraceRef.current) {
          topTitlebarGraceRef.current = false;
          clearCollapseTimer();
        }
        if (isPointerInExpandedZone()) {
          clearCollapseTimer();
        } else {
          scheduleToolbarCollapse(320);
        }
      }
    };

    const onWindowMouseDown = (e: MouseEvent) => {
      // 用户正在点击远端顶部菜单/标签或远端底部程序坞/任务栏时立即取消待唤出计时，不抢占操作
      if (toolbarCollapsed) {
        clearRevealTimer();
      }
      if (e.clientY >= window.innerHeight - 72) {
        suppressBottomTriggerRef.current = true;
      }
      clearBottomTaskbarTimer();
    };

    const onDocMouseLeave = (e: MouseEvent) => {
      const prev = lastMousePosRef.current;
      const checkX = e.clientX >= 0 ? e.clientX : prev.x;
      const exitedUpToWindowTitlebar =
        !isFullscreenRef.current &&
        e.buttons === 0 &&
        e.clientY <= 12 &&
        prev.y >= 0 &&
        prev.y <= 96 &&
        isInTriggerBandX(checkX);

      lastMousePosRef.current.insideViewport = false;
      clearRevealTimer();

      if (exitedUpToWindowTitlebar && !suppressTopTriggerRef.current) {
        // 非全屏下鼠标向上移入本窗口标题栏：立即滑出控制栏并预留充足时间供鼠标下移点击按钮
        topTitlebarGraceRef.current = true;
        clearCollapseTimer();
        if (toolbarCollapsed) {
          setToolbarCollapsed(false);
        } else {
          scheduleToolbarCollapse(1500);
        }
        return;
      }

      topTitlebarGraceRef.current = false;
      if (!toolbarCollapsed) {
        scheduleToolbarCollapse(360);
      }
    };

    window.addEventListener("mousemove", onWindowMouseMove, { passive: true });
    window.addEventListener("mousedown", onWindowMouseDown, { passive: true });
    document.documentElement.addEventListener("mouseleave", onDocMouseLeave);
    return () => {
      window.removeEventListener("mousemove", onWindowMouseMove);
      window.removeEventListener("mousedown", onWindowMouseDown);
      document.documentElement.removeEventListener("mouseleave", onDocMouseLeave);
    };
  }, [
    toolbarCollapsed,
    clearRevealTimer,
    clearCollapseTimer,
    clearBottomTaskbarTimer,
    isInTriggerBandX,
    isPointerInExpandedZone,
    scheduleToolbarCollapse,
  ]);

  useEffect(() => {
    if (toolbarPinned) {
      clearCollapseTimer();
    } else if (!toolbarCollapsed && !isPointerInExpandedZone()) {
      scheduleToolbarCollapse(topTitlebarGraceRef.current ? 1500 : 360);
    }
  }, [
    toolbarPinned,
    toolbarCollapsed,
    showComboMenu,
    clearCollapseTimer,
    isPointerInExpandedZone,
    scheduleToolbarCollapse,
  ]);

  useEffect(() => {
    return () => {
      clearToolbarTimers();
    };
  }, [clearToolbarTimers]);

  // 窗口尺寸变化时保持自定义横向拖拽位置在可视范围内，并按整数物理像素对齐杜绝亚像素模糊
  useEffect(() => {
    const clampToolbarPos = () => {
      if (
        toolbarLeftPxRef.current === null ||
        !toolbarWrapRef.current ||
        !toolbarAnchorRef.current
      ) {
        return;
      }
      const barW = toolbarWrapRef.current.offsetWidth;
      const maxLeft = Math.max(8, window.innerWidth - barW - 8);
      const clamped = Math.round(Math.min(maxLeft, Math.max(8, toolbarLeftPxRef.current)));
      toolbarLeftPxRef.current = clamped;
      toolbarAnchorRef.current.style.left = `${clamped}px`;
      toolbarAnchorRef.current.style.right = "auto";
      toolbarAnchorRef.current.style.justifyContent = "flex-start";
    };
    clampToolbarPos();
    window.addEventListener("resize", clampToolbarPos);
    return () => window.removeEventListener("resize", clampToolbarPos);
  }, [toolbarCollapsed]);

  const startToolbarDrag = (e: React.PointerEvent) => {
    if (e.button !== 0) return;
    const wrap = toolbarWrapRef.current;
    const anchor = toolbarAnchorRef.current;
    if (!wrap || !anchor) return;
    e.preventDefault();
    e.stopPropagation();
    clearToolbarTimers();

    const rect = wrap.getBoundingClientRect();
    const startClientX = e.clientX;
    const startLeft = rect.left;
    const barW = rect.width;
    isDraggingBarRef.current = true;

    const onMove = (ev: PointerEvent) => {
      const dx = ev.clientX - startClientX;
      const maxLeft = Math.max(8, window.innerWidth - barW - 8);
      const nextLeft = Math.round(Math.min(maxLeft, Math.max(8, startLeft + dx)));
      toolbarLeftPxRef.current = nextLeft;
      anchor.style.left = `${nextLeft}px`;
      anchor.style.right = "auto";
      anchor.style.justifyContent = "flex-start";
    };

    const onUp = () => {
      isDraggingBarRef.current = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  };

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

    const unlistenHostStatus = listen<RemoteHostStatusPayload>("remote-host-status", (ev) => {
      setHostStatus(ev.payload);
      setHostIsAdmin(ev.payload.host_is_admin);
      if (ev.payload.code !== "elevating") {
        setRequestingElevate(false);
      }
    });

    const unlistenLinkState = listen<RemoteLinkStatePayload>("remote-link-state", (ev) => {
      setLinkState(ev.payload);
    });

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
      unlistenHostStatus.then((f) => f());
      unlistenLinkState.then((f) => f());
      unlistenDrop.then((f) => f());
      invoke("set_local_taskbar_visible", { visible: false }).catch(() => {});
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

  // 使用 rAF 节流高频鼠标移动，并在按下/松开按键前强制清空待发队列保证拖拽事件严格保序
  const pendingMoveRef = useRef<[number, number] | null>(null);
  const rafMoveRef = useRef<number | null>(null);
  const lastCoordsRef = useRef<[number, number]>([0.5, 0.5]);
  const pressedMouseButtonsRef = useRef<Set<"left" | "right" | "middle">>(new Set());

  const cancelPendingMove = useCallback(() => {
    if (rafMoveRef.current !== null) {
      cancelAnimationFrame(rafMoveRef.current);
      rafMoveRef.current = null;
    }
    pendingMoveRef.current = null;
  }, []);

  const releaseAllPressedMouseButtons = useCallback(() => {
    if (pressedMouseButtonsRef.current.size === 0) return;
    const held = Array.from(pressedMouseButtonsRef.current);
    pressedMouseButtonsRef.current.clear();
    const [xNorm, yNorm] = lastCoordsRef.current;
    for (const button of held) {
      invoke("send_mouse_button", {
        button,
        down: false,
        xNorm,
        yNorm,
      }).catch(() => {});
    }
  }, []);

  const reconcileMouseButtons = useCallback((buttonsMask: number, coords: [number, number]) => {
    if (pressedMouseButtonsRef.current.size === 0) return;
    const checkBtn = (btn: "left" | "right" | "middle", bit: number) => {
      if (pressedMouseButtonsRef.current.has(btn) && (buttonsMask & bit) === 0) {
        pressedMouseButtonsRef.current.delete(btn);
        invoke("send_mouse_button", {
          button: btn,
          down: false,
          xNorm: coords[0],
          yNorm: coords[1],
        }).catch(() => {});
      }
    };
    // DOM PointerEvent.buttons 位掩码: 1 = Left, 2 = Right, 4 = Middle
    checkBtn("left", 1);
    checkBtn("right", 2);
    checkBtn("middle", 4);
  }, []);

  const handlePointerMove = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (!controlRef.current) return;
    const coords = computeNormCoords(e.clientX, e.clientY);
    if (!coords) return;
    lastCoordsRef.current = coords;
    reconcileMouseButtons(e.buttons, coords);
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

  const handlePointerDown = (e: React.PointerEvent<HTMLCanvasElement>) => {
    containerRef.current?.focus();
    if (!controlRef.current) return;
    reconcileModifiers(e);
    const button = mapButton(e.button);
    const coords = computeNormCoords(e.clientX, e.clientY);
    if (!button || !coords) return;
    e.preventDefault();
    cancelPendingMove();
    lastCoordsRef.current = coords;
    pressedMouseButtonsRef.current.add(button);
    try {
      e.currentTarget.setPointerCapture(e.pointerId);
    } catch {
      // 忽略部分 WebView 不支持合成 pointerId 捕获的情况
    }
    invoke("send_mouse_button", {
      button,
      down: true,
      xNorm: coords[0],
      yNorm: coords[1],
    }).catch(() => {});
  };

  const handlePointerUp = (e: React.PointerEvent<HTMLCanvasElement>) => {
    try {
      if (e.currentTarget.hasPointerCapture(e.pointerId)) {
        e.currentTarget.releasePointerCapture(e.pointerId);
      }
    } catch {
      // ignore
    }
    if (!controlRef.current) return;
    const button = mapButton(e.button);
    const coords = computeNormCoords(e.clientX, e.clientY) || lastCoordsRef.current;
    if (!button) return;
    e.preventDefault();
    cancelPendingMove();
    lastCoordsRef.current = coords;
    pressedMouseButtonsRef.current.delete(button);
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
      releaseAllPressedMouseButtons();
    }
  }, [controlEnabled, releaseAllPressedKeys, releaseAllPressedMouseButtons]);

  useEffect(() => {
    const handleBlur = () => {
      releaseAllPressedKeys();
      releaseAllPressedMouseButtons();
    };
    const handleFocus = () => {
      // 从本机其他窗口复制完切回远控窗口时，立即把最新剪贴板推送给远端
      invoke("push_local_clipboard_now").catch(() => {});
    };
    const handleVisibility = () => {
      if (document.hidden) {
        releaseAllPressedKeys();
        releaseAllPressedMouseButtons();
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
      releaseAllPressedKeys();
      releaseAllPressedMouseButtons();
    };
  }, [handleKeyDown, handleKeyUp, releaseAllPressedKeys, releaseAllPressedMouseButtons]);

  const toggleFullscreen = async () => {
    const win = getCurrentWebviewWindow();
    const next = !isFullscreenRef.current;
    if (!next) {
      clearBottomTaskbarTimer();
      invoke("set_local_taskbar_visible", { visible: false }).catch(() => {});
    }
    await win.setFullscreen(next);
    isFullscreenRef.current = next;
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
        adaptive: Boolean(p.adaptive),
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

  const handleRequestRemoteElevate = async () => {
    if (requestingElevate) return;
    setRequestingElevate(true);
    try {
      await invoke("request_remote_elevate");
      onToast("已向被控端发送管理员提权请求，如远端弹出 UAC 请确认（授权后将自动重连）");
    } catch (e) {
      setRequestingElevate(false);
      onToast(`发送提权请求失败: ${String(e)}`);
    }
  };

  const handleReconnectNow = async () => {
    try {
      await invoke("reconnect_remote_now");
    } catch (e) {
      onToast(String(e));
    }
  };

  const rateText = `${(stats.kbps / 1000).toFixed(1)} Mbps`;
  const hasLinkAlert = linkState.state !== "ok";
  const hasHostAlert = hostStatus.code !== "ok";

  return (
    <div className="remote-stage">
      {/* 顶部悬浮控制栏：收起时平滑上移至视口外 (opacity:0 + pointer-events:none) 完全零遮挡，触顶驻留后贴顶滑出 */}
      <div
        ref={toolbarAnchorRef}
        className={`remote-toolbar-anchor ${toolbarCollapsed ? "is-hidden" : "is-visible"}`}
        style={
          toolbarLeftPxRef.current !== null
            ? {
                left: `${toolbarLeftPxRef.current}px`,
                right: "auto",
                justifyContent: "flex-start",
              }
            : undefined
        }
      >
        <div ref={toolbarWrapRef} className="remote-toolbar">
            <div
              className="toolbar-drag-grip"
              onPointerDown={startToolbarDrag}
              title="按住可左右拖动工具栏位置"
            >
              <GripVertical size={14} color="#64748b" />
              <span className="pulse-dot" />
              <span style={{ fontSize: 13, fontWeight: 600 }}>{session.host_name}</span>
              <span style={{ fontSize: 11, color: "#94a3b8" }}>({session.target_ip})</span>
            </div>

            <div className="stats-pill">
              <span className="stat-col stat-fps">{stats.fps} FPS</span>
              <span className="stat-sep">·</span>
              <span
                className="stat-col stat-rtt"
                style={{
                  color:
                    stats.rtt_ms < 45
                      ? "#34d399"
                      : stats.rtt_ms < 120
                      ? "#fbbf24"
                      : "#f87171",
                }}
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
                onFocus={() => {
                  selectFocusedRef.current = true;
                  clearToolbarTimers();
                }}
                onBlur={() => {
                  selectFocusedRef.current = false;
                  scheduleToolbarCollapse(400);
                }}
                onChange={(e) => {
                  selectFocusedRef.current = false;
                  handleSelectMonitor(Number(e.target.value));
                  containerRef.current?.focus();
                }}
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
                onFocus={() => {
                  selectFocusedRef.current = true;
                  clearToolbarTimers();
                }}
                onBlur={() => {
                  selectFocusedRef.current = false;
                  scheduleToolbarCollapse(400);
                }}
                onChange={(e) => {
                  selectFocusedRef.current = false;
                  handleSelectPreset(e.target.value);
                  containerRef.current?.focus();
                }}
                title="画质与帧率档位"
              >
                {QUALITY_PRESETS.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.label}
                  </option>
                ))}
              </select>
            </div>

            {!hostIsAdmin && (
              <button
                className="btn btn-ghost btn-sm"
                style={{
                  borderColor: "rgba(251, 191, 36, 0.45)",
                  color: "#fbbf24",
                }}
                disabled={requestingElevate}
                onClick={handleRequestRemoteElevate}
                title="被控端当前未以管理员身份运行，打开组策略/任务管理器将被系统拦截；点此请求远端提权并自动重连"
              >
                <ShieldAlert size={13} />
                <span>{requestingElevate ? "提权中..." : "远端提权"}</span>
              </button>
            )}

            <button
              className={`btn btn-sm ${controlEnabled ? "btn-primary" : "btn-ghost"}`}
              onClick={() => setControlEnabled(!controlEnabled)}
              title={controlEnabled ? "点击切换为仅观看画面" : "点击启用键鼠远程控制"}
            >
              {controlEnabled ? <MousePointer size={13} /> : <Eye size={13} />}
              <span>{controlEnabled ? "控制中" : "仅观看"}</span>
            </button>

            <button
              className="btn btn-ghost btn-sm"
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

            <button
              className="btn btn-ghost btn-sm"
              onClick={toggleFullscreen}
              title={isFullscreen ? "退出全屏" : "全屏显示"}
            >
              {isFullscreen ? <Minimize2 size={13} /> : <Maximize2 size={13} />}
            </button>

            <button
              className="btn btn-ghost btn-sm"
              style={{
                borderColor: toolbarPinned ? "rgba(56, 189, 248, 0.55)" : undefined,
                color: toolbarPinned ? "#38bdf8" : "#94a3b8",
                padding: "5px 7px",
              }}
              onClick={() => setToolbarPinned((prev) => !prev)}
              title={
                toolbarPinned
                  ? "已固定常驻（点击切换为鼠标移开自动隐藏）"
                  : "点击可固定工具栏常驻"
              }
            >
              <Pin
                size={13}
                style={{
                  transform: toolbarPinned ? "none" : "rotate(45deg)",
                  transition: "transform 0.15s ease",
                }}
              />
            </button>

            <button
              className="btn btn-ghost btn-sm"
              style={{ padding: "5px 7px" }}
              onClick={() => {
                setShowComboMenu(false);
                clearToolbarTimers();
                suppressTopTriggerRef.current = true;
                setToolbarCollapsed(true);
              }}
              title="立即隐藏控制栏"
            >
              <ChevronUp size={14} />
            </button>

            <button className="btn btn-danger btn-sm" onClick={onDisconnect}>
              <PhoneOff size={13} />
              <span>断开</span>
            </button>
        </div>
      </div>

      {/* 实时异常诊断与一键自愈浮层（工具栏隐藏时同样可见，彻底避免卡死无反馈） */}
      {(hasLinkAlert || hasHostAlert) && (
        <div
          className="remote-alert-banner"
          style={{ top: toolbarCollapsed ? 12 : 62 }}
        >
          {hasLinkAlert ? (
            <>
              {linkState.state === "reconnecting" ? (
                <RefreshCw size={15} color="#38bdf8" className="spin" style={{ flexShrink: 0 }} />
              ) : (
                <WifiOff size={15} color="#fbbf24" style={{ flexShrink: 0 }} />
              )}
              <span className="remote-alert-text">{linkState.message}</span>
              <button className="btn btn-ghost btn-sm" onClick={handleReconnectNow}>
                <RefreshCw size={12} />
                <span>立即重连</span>
              </button>
              <button className="btn btn-danger btn-sm" onClick={onDisconnect}>
                <PhoneOff size={12} />
                <span>断开</span>
              </button>
            </>
          ) : (
            <>
              <ShieldAlert size={16} color="#fbbf24" style={{ flexShrink: 0 }} />
              <span className="remote-alert-text">{hostStatus.message}</span>
              {hostStatus.can_elevate && (
                <button
                  className="btn btn-primary btn-sm"
                  disabled={requestingElevate}
                  onClick={handleRequestRemoteElevate}
                >
                  <ShieldAlert size={12} />
                  <span>{requestingElevate ? "等待远端确认..." : "请求被控端提权"}</span>
                </button>
              )}
              <button className="btn btn-danger btn-sm" onClick={onDisconnect}>
                <PhoneOff size={12} />
                <span>断开</span>
              </button>
            </>
          )}
        </div>
      )}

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
          onPointerMove={handlePointerMove}
          onPointerDown={handlePointerDown}
          onPointerUp={handlePointerUp}
          onPointerCancel={handlePointerUp}
          onWheel={handleWheel}
          onContextMenu={(e) => e.preventDefault()}
        />
      </div>
    </div>
  );
};
