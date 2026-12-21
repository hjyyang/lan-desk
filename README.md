# LAN Desk

**简体中文** | [English](./README_EN.md)

**纯局域网点对点高速远程桌面与文件直传工具** —— 基于 **Tauri v2 + Rust + React** 构建，完全在局域网内直连通信，不经过任何外网中转服务器，支持 **Windows / macOS / Linux** 三端双向互控。

---

## 核心特性

- **纯内网 P2P 低延迟直连**：音画外零中转开销，千兆/万兆局域网内端到端延迟低至 `1~3 ms`。
- **三端跨平台双向互控**：Windows、macOS（Apple Silicon & Intel）、Linux 均可同时作为**控制端**与**被控端**。
- **零配置自动发现 + 跨网段直连**：基于 UDP 子网广播自动扫描在线设备（2 秒内上线感知），同时支持手动输入 `IP[:端口]` 跨子网 / VLAN 直连。
- **高性能自适应抓屏架构**：
  - **Windows**：优先采用 `Direct3D11 + DXGI Desktop Duplication` GPU 显存直读，锁屏 / UAC / HDR 场景自动无缝切换 `GDI BitBlt` 兜底。
  - **macOS / Linux**：基于原生 `CoreGraphics / ScreenCaptureKit` 与 `X11 / PipeWire Wayland` 采集，完整适配 macOS Retina 与 Linux HiDPI 1:1 坐标映射。
- **零延迟原生光标同步**：控制模式下直接使用本机原生硬件光标并实时同步远端光标形态（箭头、手型、文本输入、边框拉伸等），彻底告别双鼠标重影与延迟感；仅观看模式下自动渲染远端光标位置指示。
- **多显示器与三档画质实时切换**：支持被控端多屏一键切换，内置「极速 60帧」「均衡 30帧」「高清原画」三档动态调节，静态画面基于 `XXH3` 哈希零带宽去重。
- **局域网满速文件直传**：支持在远控窗口直接**拖拽文件投递**，也可无需开启远控画面、直接从设备卡片一键发送大文件（256 KB 流式分块直写磁盘，自动防重名覆盖）。
- **双向剪贴板同步**：远控期间跨电脑复制文本自动双向同步（内置哈希防回环，支持随时一键开关）。
- **安全可控 & 无头常驻**：支持免密秒连或自定义访问验证码（PIN），被控端可随时一键踢出连接；支持 `--headless` 无界面后台常驻模式（适合迷你主机 / 家庭服务器开机自启）。

---

## 技术栈

| 层级 | 技术选型 |
| :--- | :--- |
| **桌面框架** | Tauri v2 |
| **前端界面** | React 18 + TypeScript + Vite 6 + HTML5 Canvas (`createImageBitmap` 硬件解码) |
| **异步网络** | Rust + Tokio（TCP `NODELAY` 多路复用通道 + `socket2` / `if-addrs` UDP 广播发现） |
| **图像与哈希** | `jpeg-encoder` + `xxhash-rust` (`xxh3_64`) |
| **屏幕采集** | Windows: 原生 `windows-rs` (`DXGI` + `GDI`)；macOS / Linux: `xcap` |
| **键鼠注入** | Windows: 原生 Win32 `SendInput`；macOS / Linux: `enigo` (`CGEvent` / `x11rb` / `wayland`) |
| **剪贴板与对话框** | `arboard` + `rfd` |

---

## 快速开始（本地开发）

### 环境要求

- **Node.js** `>= 20` 与 **pnpm**（推荐 `v11`）
- **Rust** `stable` 工具链（`rustc` / `cargo`）
- **Linux 额外系统依赖**（Ubuntu / Debian）：
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    pkg-config build-essential curl wget file libssl-dev libclang-dev \
    libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf \
    libdbus-1-dev libwayland-dev libegl-dev libgl-dev \
    libxcb1-dev libxrandr-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-xfixes0-dev \
    libxkbcommon-dev libpipewire-0.3-dev libspa-0.2-dev libgbm-dev libdrm-dev
  ```

### 安装与运行

```bash
# 1. 安装前端依赖
pnpm install

# 2. 启动开发调试窗口
pnpm tauri dev

# 3. 运行后端单元测试（含握手、抓屏防黑帧与文件分块传输回归测试）
cd src-tauri && cargo test
```

---

## 打包发布

### 本机打包当前系统安装包

```bash
pnpm tauri build
```

- **Windows 产物**：`src-tauri/target/release/lan-desk.exe` 及 `bundle/nsis/`、 `bundle/msi/`
- **macOS 产物**：`src-tauri/target/release/bundle/dmg/`
- **Linux 产物**：`src-tauri/target/release/bundle/deb/` 与 `bundle/appimage/`

### GitHub Actions 云端一键发版与三端打包

项目已内置 [`pnpm release`](./scripts/release.mjs) 一键发版脚本与 [`.github/workflows/build.yml`](./.github/workflows/build.yml) 多平台矩阵工作流：
- 本地执行 `pnpm release`（自动升级版本号、提交、打 `v*` 标签并推送），或在 GitHub **Actions** 页面手动点击 **Run workflow**；
- 自动并行产出 **Windows (x64 安装包 `-setup.exe` / `.msi` + 免安装绿色单文件 `-portable.exe`)**、**macOS (Apple Silicon + Intel `.dmg`)**、**Linux (x64 `.deb` / `.rpm` / `.AppImage`)** 全套产物并上传至 GitHub Releases。

---

## 各系统使用与权限说明

1. **Windows**
   - 首次启动若弹出 Windows Defender 防火墙提示，请勾选允许**专用网络（局域网）**通信。
   - 无显示器迷你主机可使用无头被控模式启动：`lan-desk.exe --headless`。
2. **macOS**
   - 若安装未签名的 `.dmg` 首次打开提示“无法验证开发者 / 已损坏”，在终端执行一次放行命令：
     ```bash
     sudo xattr -rd com.apple.quarantine "/Applications/LAN Desk.app"
     ```
   - 作为**被控端**时，首次连接需在 **系统设置 → 隐私与安全性** 中为 `LAN Desk` 开启 **「本地网络」**、**「屏幕录制」** 与 **「辅助功能」** 权限（辅助功能开启后无需重启即刻生效）。
3. **Linux**
   - X11 桌面环境（如 `Ubuntu on Xorg`）开箱即支持完整屏幕采集与全局键鼠被控；Wayland 环境下建议使用支持虚拟输入协议的合成器或切换至 Xorg 会话。
4. **网络端口说明**
   - `UDP 41234`：局域网设备在线心跳与刷新探测广播。
   - `TCP 41235`（端口被占用时自动顺延至 `41235~41245`，支持同机多实例自测）：鉴权握手、控制指令、实时视频流与文件分块传输。
