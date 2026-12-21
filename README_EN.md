# LAN Desk

[简体中文](./README.md) | **English**

**High-speed peer-to-peer LAN remote desktop & direct file transfer** — Built with **Tauri v2 + Rust + React**, communicating directly over your local network without any external relay servers, with full bidirectional control across **Windows, macOS, and Linux**.

---

## Key Features

- **Pure LAN P2P Low-Latency Streaming**: Zero cloud or relay overhead, delivering `1–3 ms` end-to-end latency on Gigabit / 10GbE local networks.
- **Cross-Platform Bidirectional Control**: Windows, macOS (Apple Silicon & Intel), and Linux can each act as both **controller** and **controlled host**.
- **Zero-Config Auto-Discovery & Cross-Subnet Direct Connect**: Automatically discovers online peers via UDP subnet broadcast within 2 seconds, plus manual `IP[:Port]` direct connection across subnets and VLANs.
- **High-Performance Adaptive Screen Capture**:
  - **Windows**: Prioritizes `Direct3D11 + DXGI Desktop Duplication` GPU VRAM readback, seamlessly falling back to `GDI BitBlt` across lock screens, UAC prompts, or HDR tone-mapped displays.
  - **macOS / Linux**: Native capture powered by `CoreGraphics / ScreenCaptureKit` and `X11 / PipeWire Wayland`, with 1:1 coordinate alignment on macOS Retina and Linux HiDPI displays.
- **Zero-Latency Native Cursor Sync**: Uses your local OS hardware cursor in control mode while synchronizing remote cursor shapes (`default`, `pointer`, `text`, resize arrows, etc.) in real time — eliminating double-cursor ghosting and input lag; renders a vector remote cursor indicator in view-only mode.
- **Multi-Monitor & Live Quality Presets**: Switch remote monitors on the fly and choose between **Fast 60 FPS**, **Balanced 30 FPS**, and **HD Original** presets, with `XXH3` frame hash deduplication for near-zero idle bandwidth.
- **Full-Speed LAN File Transfer**: Drag and drop files directly onto the remote desktop window, or send large files in one click straight from a peer card without opening a remote desktop session (256 KB streaming chunks written directly to disk with automatic collision-safe naming).
- **Bidirectional Clipboard Sync**: Automatically synchronizes copied text across machines during a session (with hash loop prevention and a one-click toggle).
- **Secure Access & Headless Daemon Mode**: Connect password-free on trusted LANs or require an access PIN, kick active sessions anytime from the host, and run `--headless` for monitorless mini-PCs or home servers.

---

## Tech Stack

| Layer | Technology |
| :--- | :--- |
| **Desktop Framework** | Tauri v2 |
| **Frontend UI** | React 18 + TypeScript + Vite 6 + HTML5 Canvas (`createImageBitmap` hardware decoding) |
| **Async Networking** | Rust + Tokio (multiplexed TCP `NODELAY` stream + `socket2` / `if-addrs` UDP broadcast discovery) |
| **Image & Hashing** | `jpeg-encoder` + `xxhash-rust` (`xxh3_64`) |
| **Screen Capture** | Windows: native `windows-rs` (`DXGI` + `GDI`); macOS / Linux: `xcap` |
| **Input Injection** | Windows: native Win32 `SendInput`; macOS / Linux: `enigo` (`CGEvent` / `x11rb` / `wayland`) |
| **Clipboard & Dialogs** | `arboard` + `rfd` |

---

## Getting Started (Local Development)

### Prerequisites

- **Node.js** `>= 20` and **pnpm** (`v11` recommended)
- **Rust** `stable` toolchain (`rustc` / `cargo`)
- **Additional Linux System Dependencies** (Ubuntu / Debian):
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    pkg-config build-essential curl wget file libssl-dev libclang-dev \
    libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf \
    libdbus-1-dev libwayland-dev libegl-dev libgl-dev \
    libxcb1-dev libxrandr-dev libxcb-randr0-dev libxcb-shm0-dev libxcb-xfixes0-dev \
    libxkbcommon-dev libpipewire-0.3-dev libspa-0.2-dev libgbm-dev libdrm-dev
  ```

### Install & Run

```bash
# 1. Install frontend dependencies
pnpm install

# 2. Launch development window
pnpm tauri dev

# 3. Run Rust backend tests (handshake, anti-black-frame capture & chunked file transfer)
cd src-tauri && cargo test
```

---

## Building & Packaging

### Build for Your Current OS

```bash
pnpm tauri build
```

- **Windows Artifacts**: `src-tauri/target/release/lan-desk.exe`, `bundle/nsis/`, `bundle/msi/`
- **macOS Artifacts**: `src-tauri/target/release/bundle/dmg/`
- **Linux Artifacts**: `src-tauri/target/release/bundle/deb/`, `bundle/rpm/`, `bundle/appimage/`

### One-Command Release & Automated Multi-Platform Builds

Includes [`pnpm release`](./scripts/release.mjs) and a matrix CI/CD workflow in [`.github/workflows/build.yml`](./.github/workflows/build.yml):
- Run `pnpm release` locally (automatically bumps version files, commits, tags `v*`, and pushes), or click **Run workflow** under the **Actions** tab;
- Automatically builds and uploads **Windows (x64 `-setup.exe` / `.msi` installers + standalone `-portable.exe`)**, **macOS (Apple Silicon + Intel `.dmg`)**, and **Linux (x64 `.deb` / `.rpm` / `.AppImage`)** directly to GitHub Releases.

---

## Platform Permissions & Network Notes

1. **Windows**
   - Allow **Private networks** if prompted by Windows Defender Firewall on first launch.
   - Start in background headless host mode on headless mini-PCs with: `lan-desk.exe --headless`.
2. **macOS**
   - If opening an unsigned `.dmg` build for the first time shows an unverified developer / damaged warning, clear the quarantine attribute once in Terminal:
     ```bash
     sudo xattr -rd com.apple.quarantine "/Applications/LAN Desk.app"
     ```
   - When acting as a **controlled host**, enable **Local Network**, **Screen Recording**, and **Accessibility** for `LAN Desk` in **System Settings → Privacy & Security** (Accessibility takes effect immediately without restarting).
3. **Linux**
   - X11 desktop sessions (such as `Ubuntu on Xorg`) work out of the box for both screen capture and global input injection; on Wayland, use a compositor supporting virtual input protocols or switch to an Xorg session for full remote input control.
4. **Network Ports**
   - `UDP 41234`: LAN peer presence heartbeat and active discovery probes.
   - `TCP 41235` (auto-increments across `41235–41245` if occupied, enabling multi-instance local testing): authentication handshake, control signaling, real-time video frames, and chunked file transfers.
