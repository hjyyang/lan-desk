# AGENTS.md — LAN Desk AI 开发与架构指南

本文档为 AI 编程助手（Antigravity / Claude Code / Codex / Cursor / Copilot 等）提供项目架构上下文、协议规范与平台关键约束。修改代码前请先阅读对应章节，避免引入回归问题。

---

## 1. 项目概览

- **定位**：纯局域网点对点（P2P）低延迟远程桌面控制与高速文件直传桌面客户端，无任何外网服务端依赖，支持 **Windows / macOS / Linux** 三端双向互控。
- **技术栈**：Tauri v2 + React 18 + TypeScript + Vite 6（前端） / Rust 2021 + Tokio（后端） / **pnpm v11**（包管理）。

---

## 2. 目录与核心模块职责

```text
lan-desk/
├── src/                          # React 前端界面
│   ├── App.tsx                   # 顶层状态路由（设备面板 vs 远控会话）、PIN 验证弹窗、全局事件监听
│   ├── types.ts                  # 前后端 IPC 数据结构与画质预设 (QUALITY_PRESETS)
│   ├── styles.css                # 全局深色玻璃拟态样式与远控工具栏/画布样式
│   └── components/
│       ├── Dashboard.tsx         # 本机被控配置（开关/PIN/剪贴板/目录）、局域网设备列表、手动 IP 直连
│       ├── RemoteSession.tsx     # 远控全屏画布、二进制帧拉取渲染循环、键鼠采集、拖拽传文件、顶部状态栏
│       └── TransferDrawer.tsx    # 文件收发实时进度与速率浮窗
├── src-tauri/                    # Rust 后端核心
│   ├── Info.plist                # macOS 屏幕录制 (NSScreenCapture) 与本地网络 (NSLocalNetwork) 权限声明
│   ├── tauri.conf.json           # Tauri v2 窗口、构建与打包配置
│   └── src/
│       ├── main.rs               # Tauri 命令入口、配置持久化 (settings.json)、`--headless` 无头模式与端到端测试
│       ├── protocol.rs           # TCP 二进制分包协议 (ControlJson / VideoFrame / FileChunk) 编解码
│       ├── discovery.rs          # UDP 41234 局域网广播心跳、主动探测 (Probe) 与在线设备 TTL 管理
│       ├── server.rs             # 被控端 TCP 服务端：鉴权、独立抓屏编码线程、watch 最新帧零堆积发送、输入与文件接收
│       ├── client.rs             # 控制端 TCP 客户端：会话管理、RTT/FPS/Mbps 统计、二进制帧 IPC 桥接、文件发送
│       ├── capture.rs            # 跨平台屏幕采集（Windows: WGC+DXGI+GDI 三级自适应；macOS/Linux: xcap）与 XXH3 帧哈希去重
│       ├── input.rs              # 跨平台键鼠注入（Windows: Win32 SendInput；macOS/Linux: enigo）与防卡键释放
│       ├── transfer.rs           # 256KB 流式文件分块收发、文件名安全清洗与重名自动编号
│       ├── clipboard.rs          # 基于 arboard 的跨平台双向文本剪贴板同步（带 XXH3 哈希防回环）
│       └── autostart.rs          # 跨平台开机自启动管理（Windows 注册表 / macOS LaunchAgent / Linux XDG Autostart）
└── .github/workflows/build.yml   # Windows / macOS (ARM64+x64) / Linux 多平台自动构建发布工作流
```

---

## 3. 网络与 IPC 协议规范

1. **端口约定**：
   - `UDP 41234` (`DISCOVERY_PORT`)：局域网 JSON 心跳广播（`magic: "LANDESK_V1"`）。
   - `TCP 41235` (`SERVICE_PORT`)：主远控与文件服务端口；若单机双开自测占用，服务端会自动顺延绑定 `41235..=41245` 并标记为次要实例（不覆盖主配置文件）。
2. **TCP 外层包格式** (`protocol.rs`)：
   - 固定 5 字节包头：`[PacketKind: u8, PayloadLen: u32 BE]` + `Payload`（最大限制 `32 MB`）。
   - `PacketKind`: `1 = ControlJson`（`ControlMessage` 枚举）、`2 = VideoFrame`、`3 = FileChunk`。
3. **视频帧协议与向后兼容** (`VideoFrameData`)：
   - TCP 载荷前 **14 字节**头：`seq: u32 BE`, `packed_mon: u16 BE`（低 8 位为 `monitor_index`，高 8 位复用存放 `cursor_shape: u8` 以保持 14 字节线格式双向兼容）, `width: u16 BE`, `height: u16 BE`, `cursor_x_norm: u16 BE`, `cursor_y_norm: u16 BE`，随后紧跟 JPEG 数据。
   - **前端拉帧 IPC** (`wait_next_frame`)：直接通过 `tauri::ipc::Response` 返回裸二进制 `ArrayBuffer`（零 Base64 / JSON 开销），前 **14 字节**头为：`width u16 BE`, `height u16 BE`, `seq u32 BE`, `cursor_x_norm u16 BE`, `cursor_y_norm u16 BE`, `cursor_shape u8`, `pad u8`，偏移 `14..` 为 JPEG 字节流。
4. **零积压发帧设计**：
   - 被控端抓屏线程与网络发送协程之间、控制端网络接收协程与前端渲染循环之间均采用 `tokio::sync::watch` 通道传递最新帧，网络波动时自动丢弃过时中间帧，绝不产生画面延迟堆积。

---

## 4. 关键技术约束与防回归铁律（修改必读）

### 4.1 Windows WGC + DXGI 三级抓屏防闪烁铁律 (`capture.rs`)
- **首选 WGC (`Windows.Graphics.Capture`)**：在 Windows 10 2004+ / Windows 11 上优先使用 `WgcCapturer`（`CreateForMonitor` + `Direct3D11CaptureFramePool::CreateFreeThreaded`），由 DWM 合成器（`dwmcore`）在全部 DirectComposition 子图层、毛玻璃（`backdrop-filter: blur`）及硬件叠加平面（MPO）原子合成完毕后输出完整帧，并强制 `SetIsCursorCaptureEnabled(false)` 保持零延迟单硬件光标（若旧系统不支持隐藏光标则自动回退 DXGI）。同时必须在 `Map` + `Unmap` 完成 GPU 拷贝后才可调用 `frame.Close()` 归还帧缓冲池。
- `IDXGIOutputDuplication::AcquireNextFrame`（旧系统回退路径）在**仅有硬件鼠标移动/变形、桌面未发生重绘**时也会返回 `Ok(())`，此时 **`frame_info.LastPresentTime == 0`**，且 `ppDesktopResource` 纹理内容为全 0（纯黑）！
- **铁律**：必须严格校验 `frame_info.LastPresentTime > 0` 且纹理宽高/格式（`B8G8R8A8_UNORM` / `B8G8R8X8_UNORM`）匹配时，才允许 `CopyResource` 更新 `last_raw`；当 `LastPresentTime == 0` 时必须立即 `ReleaseFrame()` 并保留上一帧 `last_raw` 缓存。
- 当连接静态桌面导致新创建的 `DxgiCapturer` 尚未收到首个增量帧（`!has_frame`）时，**禁止销毁 `self.dxgi`**，应保留该实例并用干净的 GDI `BitBlt` 首帧调用 `seed_initial_frame` 初始化缓存，避免周期性销毁重建抖动。
- **GPU 拷贝锁同步铁律**：`ID3D11DeviceContext::CopyResource` 仅向用户态命令缓冲录制异步指令，**严禁在 `Map` 完成 GPU 同步与 `Unmap` 之前提前调用 `dupl.ReleaseFrame()`**，否则会提前释放 DXGI 共享表面 `KeyedMutex`，导致 DWM 在毛玻璃弹窗等高频多层 DirectComposition 过渡动画期间并发改写纹理产生旧帧回闪或局部瓦片撕裂。

### 4.2 三端高分屏（HiDPI / Retina）坐标 1:1 对齐铁律 (`capture.rs` & `input.rs`)
- **Windows**：启动时调用 `SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`，显示器几何与 `SendInput` 均为物理像素。
- **macOS**：
  - `xcap` 的 `monitor.x()/y()/width()/height()`（底层 `CGDisplayBounds`）与 `CGEvent` 鼠标定位均为**逻辑点 (Points)**，切勿乘除 `scale_factor`；在后台线程枚举显示器与读取光标时必须使用纯 CoreGraphics API（`monitor.name()` / `CGEvent::location()`），严禁跨线程调用 AppKit `NSScreen` 或 `NSEvent`。
  - **鼠标与拖拽注入铁律**：禁止在 macOS 上使用 `enigo 0.6` 的 `Mouse` 实现（其 `move_mouse(Abs)` 将增量算反为 `current_x - x` 且在后台线程调用 `NSEvent::pressedMouseButtons()` 丢失 `LeftMouseDragged` 状态，会导致拖拽窗口向反方向飞出屏幕或拖不动）；必须使用 `input.rs` 中原生 `CGEvent` 注入器（正向增量 `x - prev_x` + 显式维护按下按键状态发送 `LeftMouseDragged`/`RightMouseDragged`/`OtherMouseDragged`），且全局最多触发一次 `AXIsProcessTrusted` 授权弹窗。
  - **抓屏防闪烁铁律**：macOS 优先调用 `CGDisplayCreateImage` 直接读取 WindowServer 原子合成帧缓冲（原生 `ColorType::Bgra` 零通道翻转，回退使用 `kCGWindowListOptionOnScreenOnly` 而非 `OptionAll`），并在已获有效帧后对偶发瞬时采集中断保持上一帧（`< 45` 帧不切 `640×360` 占位帧），杜绝点击底部程序坞（Dock）弹起应用时离屏过渡图层或分辨率跳变造成的画面闪烁。
- **Linux**：`xcap` 内部将 X11 坐标除以了 `scale_factor`，而 `enigo` (`x11rb` XTest) 使用原始 X11 物理像素，因此 Linux 枚举显示器时必须乘回 `scale_factor` 还原为物理像素。
- **滚轮方向**：协议中向上滚为 `delta_y = +120`、向下滚为 `-120`（与 Win32 `WHEEL_DELTA` 一致）；而在 `enigo::Mouse::scroll(steps, Axis::Vertical)` 中正数为向下滚，非 Windows 端必须取反（`-delta_y / 120`）。

### 4.3 前端 Canvas 渲染与光标规范 (`RemoteSession.tsx` & `styles.css`)
- **禁止在 `<canvas>` JSX 上绑定响应式 `width={...}` / `height={...}` 属性**：按 HTML5 规范，React 每次重设 `canvas.width` DOM 属性都会将画布清空为纯黑（例如每秒推送的 `stats` 触发重渲染时会导致黑屏闪烁）。画布分辨率只能由 `renderLoop` 在 `ctx.drawImage` 同一同步微任务内按需修改。
- **单光标零延迟体验**：被控端**不将软件光标烧录进视频帧位图**。在「控制中」模式下，前端直接使用本机硬件光标并动态同步 `canvas.style.cursor`（不要使用 `cursor: crosshair` 以免出现十字重影，也不要通过 `setState` 更新光标以免引发整树重渲染）；仅在「仅观看」模式下由 Canvas 叠加绘制 `drawRemoteCursorOverlay`。
- **状态栏防抖动**：顶部 `.stats-pill` 使用 `tabular-nums` 与固定 `ch` 列宽右对齐，码率统一使用 `Mbps` 单位，避免数值位数每秒变化引起工具栏左右抖动。

### 4.4 包管理器与构建配置约定
- 本项目使用 **pnpm v11**：依赖构建脚本白名单必须在 `pnpm-workspace.yaml` 中使用 `allowBuilds`（如 `esbuild: true`），**禁止**在 `package.json` 中写已废弃的 `"pnpm": { "onlyBuiltDependencies": ... }`。

---

## 5. 常用验证命令

每次修改代码后，请通过以下命令完成验证：

```bash
# 前端 TypeScript 类型检查 + Vite 生产打包检查
pnpm build

# Rust 后端编译 + 自动化回归测试（包含握手鉴权、连续抓屏防黑帧检测、文件分块传输校验）
cd src-tauri && cargo test
```
