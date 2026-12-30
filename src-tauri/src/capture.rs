use crate::protocol::MonitorDescriptor;
use jpeg_encoder::{ColorType, Encoder};
use xxhash_rust::xxh3::xxh3_64;

pub struct EncodedFrameResult {
    pub width: u16,
    pub height: u16,
    pub cursor_x_norm: u16,
    pub cursor_y_norm: u16,
    pub cursor_shape: u8,
    pub jpeg: Vec<u8>,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use windows::core::{IInspectable, Interface};
    use windows::Foundation::{EventRegistrationToken, TypedEventHandler};
    use windows::Graphics::Capture::{
        Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
        GraphicsCaptureSession,
    };
    use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
    use windows::Graphics::DirectX::DirectXPixelFormat;
    use windows::Graphics::SizeInt32;
    use windows::Win32::Foundation::{BOOL, HMODULE, LPARAM, RECT, TRUE};
    use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_BOX,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutputDuplication, IDXGIResource, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
    };
    use windows::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
        GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, MONITORINFOEXW, SRCCOPY,
    };
    use windows::Win32::System::WinRT::Direct3D11::{
        CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
    };
    use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
    use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
    use windows::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, IDC_APPSTARTING,
        IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
        IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
    };

/// 启用每显示器 DPI 感知 v2，确保截屏分辨率与鼠标坐标 1:1 对应物理像素
pub fn init_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

unsafe extern "system" fn monitor_enum_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = &mut *(lparam.0 as *mut Vec<MonitorDescriptor>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;

    if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _).as_bool() {
        let rc = info.monitorInfo.rcMonitor;
        let width = (rc.right - rc.left).max(1) as u32;
        let height = (rc.bottom - rc.top).max(1) as u32;
        let is_primary = (info.monitorInfo.dwFlags & 1) != 0;

        let raw_name = &info.szDevice;
        let nul_pos = raw_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(raw_name.len());
        let dev_name = String::from_utf16_lossy(&raw_name[..nul_pos]);

        list.push(MonitorDescriptor {
            index: 0,
            name: if is_primary {
                format!("主显示器 ({width}×{height})")
            } else {
                format!("{dev_name} ({width}×{height})")
            },
            width,
            height,
            left: rc.left,
            top: rc.top,
            is_primary,
        });
    }
    TRUE
}

pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
    let mut list: Vec<MonitorDescriptor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(monitor_enum_proc),
            LPARAM(&mut list as *mut _ as isize),
        );
    }
    // 主显示器优先排在索引 0
    list.sort_by(|a, b| b.is_primary.cmp(&a.is_primary).then(a.left.cmp(&b.left)));
    for (idx, m) in list.iter_mut().enumerate() {
        m.index = idx;
        if !m.is_primary {
            m.name = format!("显示器 {} ({}×{})", idx + 1, m.width, m.height);
        }
    }
    list
}

struct SystemCursors {
    arrow: usize,
    hand: usize,
    ibeam: usize,
    wait: usize,
    appstarting: usize,
    sizewe: usize,
    sizens: usize,
    sizenwse: usize,
    sizenesw: usize,
    sizeall: usize,
    no: usize,
    cross: usize,
    help: usize,
}

fn system_cursors() -> &'static SystemCursors {
    static CACHE: OnceLock<SystemCursors> = OnceLock::new();
    CACHE.get_or_init(|| unsafe {
        let load = |id| LoadCursorW(None, id).map(|h| h.0 as usize).unwrap_or(0);
        SystemCursors {
            arrow: load(IDC_ARROW),
            hand: load(IDC_HAND),
            ibeam: load(IDC_IBEAM),
            wait: load(IDC_WAIT),
            appstarting: load(IDC_APPSTARTING),
            sizewe: load(IDC_SIZEWE),
            sizens: load(IDC_SIZENS),
            sizenwse: load(IDC_SIZENWSE),
            sizenesw: load(IDC_SIZENESW),
            sizeall: load(IDC_SIZEALL),
            no: load(IDC_NO),
            cross: load(IDC_CROSS),
            help: load(IDC_HELP),
        }
    })
}

/// 将 Win32 HCURSOR 映射为紧凑光标形态枚举码，供控制端零延迟同步本地硬件光标样式
fn map_hcursor_to_shape(hcur: HCURSOR) -> u8 {
    let raw = hcur.0 as usize;
    if raw == 0 {
        return 0;
    }
    let sc = system_cursors();
    if raw == sc.arrow {
        0 // default
    } else if raw == sc.hand {
        1 // pointer
    } else if raw == sc.ibeam {
        2 // text
    } else if raw == sc.wait {
        3 // wait
    } else if raw == sc.appstarting {
        4 // progress
    } else if raw == sc.sizewe {
        5 // ew-resize
    } else if raw == sc.sizens {
        6 // ns-resize
    } else if raw == sc.sizenwse {
        7 // nwse-resize
    } else if raw == sc.sizenesw {
        8 // nesw-resize
    } else if raw == sc.sizeall {
        9 // move
    } else if raw == sc.no {
        10 // not-allowed
    } else if raw == sc.cross {
        11 // crosshair
    } else if raw == sc.help {
        12 // help
    } else {
        0
    }
}

/// 读取当前系统鼠标位置并归一化到当前显示器 (0..65535)，以及光标形态编号
pub fn get_cursor_state(mon: &MonitorDescriptor) -> (u16, u16, u8) {
    unsafe {
        let mut ci = CURSORINFO {
            cbSize: std::mem::size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0 {
            let shape = map_hcursor_to_shape(ci.hCursor);
            let rx = ci.ptScreenPos.x - mon.left;
            let ry = ci.ptScreenPos.y - mon.top;
            if rx >= 0 && ry >= 0 && rx < mon.width as i32 && ry < mon.height as i32 {
                let nx = ((rx as u64 * 65535) / (mon.width.max(1) as u64)).min(65534) as u16;
                let ny = ((ry as u64 * 65535) / (mon.height.max(1) as u64)).min(65534) as u16;
                return (nx, ny, shape);
            }
            return (0xFFFF, 0xFFFF, shape);
        }
    }
    (0xFFFF, 0xFFFF, 0)
}

enum WgcCaptureError {
    Lost,
}

struct WgcSignal {
    ready: Mutex<bool>,
    cv: Condvar,
    closed: AtomicBool,
}

struct FindHmonCtx {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    found: Option<HMONITOR>,
}

unsafe extern "system" fn find_hmonitor_proc(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut FindHmonCtx);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if GetMonitorInfoW(hmon, &mut info).as_bool() {
        let rc = info.rcMonitor;
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        if rc.left == ctx.left && rc.top == ctx.top && w == ctx.width && h == ctx.height {
            ctx.found = Some(hmon);
            return BOOL(0);
        }
    }
    TRUE
}

fn find_hmonitor_for_descriptor(mon: &MonitorDescriptor) -> Option<HMONITOR> {
    let mut ctx = FindHmonCtx {
        left: mon.left,
        top: mon.top,
        width: mon.width,
        height: mon.height,
        found: None,
    };
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(find_hmonitor_proc),
            LPARAM(&mut ctx as *mut _ as isize),
        );
    }
    ctx.found
}

fn find_dxgi_adapter_for_monitor(mon: &MonitorDescriptor) -> Option<IDXGIAdapter1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut adapter_idx = 0;
        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            adapter_idx += 1;
            let mut output_idx = 0;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                output_idx += 1;
                if let Ok(desc) = output.GetDesc() {
                    let rc = desc.DesktopCoordinates;
                    if rc.left == mon.left
                        && rc.top == mon.top
                        && (rc.right - rc.left) as u32 == mon.width
                        && (rc.bottom - rc.top) as u32 == mon.height
                    {
                        return Some(adapter);
                    }
                }
            }
        }
        None
    }
}

/// Windows.Graphics.Capture (WGC) DWM 视觉树原子合成采集器：
/// 直接在 DWM 合成器 (dwmcore) 完成全部 DirectComposition 多层图层与毛玻璃动画栅格化后输出完整帧，
/// 彻底根治传统 IDXGIOutputDuplication 在 Electron/Chromium 动态升降级 DirectComposition 子图层时的局部旧图层回闪与撕裂问题。
struct WgcCapturer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    _d3d_winrt: IDirect3DDevice,
    item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    arrived_token: EventRegistrationToken,
    closed_token: EventRegistrationToken,
    staging: ID3D11Texture2D,
    signal: Arc<WgcSignal>,
    width: u32,
    height: u32,
    last_raw: Vec<u8>,
    has_frame: bool,
    last_fresh_frame_at: Instant,
    last_probe_at: Instant,
    last_gdi_probe_hash: Option<u64>,
}

impl WgcCapturer {
    fn new(mon: &MonitorDescriptor) -> Result<Self, String> {
        unsafe {
            let _ = RoInitialize(RO_INIT_MULTITHREADED);

            if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
                return Err("当前系统不支持 Windows.Graphics.Capture".into());
            }

            let hmon = find_hmonitor_for_descriptor(mon)
                .ok_or_else(|| "未找到匹配的 HMONITOR".to_string())?;

            let interop =
                windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
                    .map_err(|e| format!("获取 IGraphicsCaptureItemInterop 失败: {e}"))?;
            let item: GraphicsCaptureItem = interop
                .CreateForMonitor(hmon)
                .map_err(|e| format!("CreateForMonitor 失败: {e}"))?;

            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;

            if let Some(adapter) = find_dxgi_adapter_for_monitor(mon) {
                let _ = D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                );
            }

            if device.is_none() || context.is_none() {
                D3D11CreateDevice(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
                .map_err(|e| format!("WGC D3D11CreateDevice 失败: {e}"))?;
            }

            let device = device.ok_or("WGC D3D11Device 为空")?;
            let context = context.ok_or("WGC D3D11DeviceContext 为空")?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| format!("IDXGIDevice 转换失败: {e}"))?;
            let inspectable = CreateDirect3D11DeviceFromDXGIDevice(&dxgi_device)
                .map_err(|e| format!("CreateDirect3D11DeviceFromDXGIDevice 失败: {e}"))?;
            let d3d_winrt: IDirect3DDevice = inspectable
                .cast()
                .map_err(|e| format!("IDirect3DDevice 转换失败: {e}"))?;

            let size = SizeInt32 {
                Width: mon.width as i32,
                Height: mon.height as i32,
            };
            let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
                &d3d_winrt,
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                2,
                size,
            )
            .map_err(|e| format!("CreateFreeThreaded 失败: {e}"))?;

            let session = frame_pool
                .CreateCaptureSession(&item)
                .map_err(|e| {
                    let _ = frame_pool.Close();
                    format!("CreateCaptureSession 失败: {e}")
                })?;

            // 铁律：必须关闭光标烧录以保持单硬件光标零延迟体验；若旧版系统不支持隐藏光标则回退 DXGI
            if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err(format!("WGC 不支持隐藏硬件光标: {e}"));
            }
            // Win11 / Win10 2104+ 自动关闭屏幕录制黄色边框（旧版 Win10 不支持该接口则静默忽略）
            let _ = session.SetIsBorderRequired(false);

            let signal = Arc::new(WgcSignal {
                ready: Mutex::new(false),
                cv: Condvar::new(),
                closed: AtomicBool::new(false),
            });

            let sig_arrived = signal.clone();
            let arrived_token = frame_pool
                .FrameArrived(&TypedEventHandler::<
                    Direct3D11CaptureFramePool,
                    IInspectable,
                >::new(move |_, _| {
                    if let Ok(mut g) = sig_arrived.ready.lock() {
                        *g = true;
                    }
                    sig_arrived.cv.notify_all();
                    Ok(())
                }))
                .map_err(|e| {
                    let _ = session.Close();
                    let _ = frame_pool.Close();
                    format!("注册 FrameArrived 失败: {e}")
                })?;

            let sig_closed = signal.clone();
            let closed_token = item
                .Closed(&TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(
                    move |_, _| {
                        sig_closed.closed.store(true, Ordering::Release);
                        sig_closed.cv.notify_all();
                        Ok(())
                    },
                ))
                .map_err(|e| {
                    let _ = frame_pool.RemoveFrameArrived(arrived_token);
                    let _ = session.Close();
                    let _ = frame_pool.Close();
                    format!("注册 Closed 失败: {e}")
                })?;

            let tex_desc = D3D11_TEXTURE2D_DESC {
                Width: mon.width,
                Height: mon.height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };

            let mut staging: Option<ID3D11Texture2D> = None;
            if let Err(e) = device.CreateTexture2D(&tex_desc, None, Some(&mut staging)) {
                let _ = frame_pool.RemoveFrameArrived(arrived_token);
                let _ = item.RemoveClosed(closed_token);
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err(format!("WGC 创建 Staging 纹理失败: {e}"));
            }
            let Some(staging) = staging else {
                let _ = frame_pool.RemoveFrameArrived(arrived_token);
                let _ = item.RemoveClosed(closed_token);
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err("WGC Staging 纹理为空".into());
            };

            if let Err(e) = session.StartCapture() {
                let _ = frame_pool.RemoveFrameArrived(arrived_token);
                let _ = item.RemoveClosed(closed_token);
                let _ = session.Close();
                let _ = frame_pool.Close();
                return Err(format!("StartCapture 失败: {e}"));
            }

            let now = Instant::now();
            Ok(Self {
                device,
                context,
                _d3d_winrt: d3d_winrt,
                item,
                frame_pool,
                session,
                arrived_token,
                closed_token,
                staging,
                signal,
                width: mon.width,
                height: mon.height,
                last_raw: vec![0u8; (mon.width * mon.height * 4) as usize],
                has_frame: false,
                last_fresh_frame_at: now,
                last_probe_at: now,
                last_gdi_probe_hash: None,
            })
        }
    }

    fn drain_latest_frame(&self) -> Option<Direct3D11CaptureFrame> {
        let mut latest: Option<Direct3D11CaptureFrame> = None;
        for _ in 0..4 {
            match self.frame_pool.TryGetNextFrame() {
                Ok(frame) => {
                    if let Some(prev) = latest.replace(frame) {
                        let _ = prev.Close();
                    }
                }
                Err(_) => break,
            }
        }
        latest
    }

    fn capture_bgra(&mut self, out_buf: &mut Vec<u8>) -> Result<bool, WgcCaptureError> {
        if self.signal.closed.load(Ordering::Acquire) {
            return Err(WgcCaptureError::Lost);
        }

        let mut frame_opt = self.drain_latest_frame();
        if frame_opt.is_none() {
            let wait_ms = if self.has_frame { 8 } else { 45 };
            if let Ok(guard) = self.signal.ready.lock() {
                if !*guard {
                    let _ = self
                        .signal
                        .cv
                        .wait_timeout(guard, Duration::from_millis(wait_ms));
                }
            }
            if self.signal.closed.load(Ordering::Acquire) {
                return Err(WgcCaptureError::Lost);
            }
            frame_opt = self.drain_latest_frame();
        }

        if let Some(frame) = frame_opt {
            if let Ok(mut g) = self.signal.ready.lock() {
                *g = false;
            }

            let content_size = frame.ContentSize().map_err(|_| {
                let _ = frame.Close();
                WgcCaptureError::Lost
            })?;
            if content_size.Width != self.width as i32 || content_size.Height != self.height as i32
            {
                let _ = frame.Close();
                return Err(WgcCaptureError::Lost);
            }

            unsafe {
                let surface = frame.Surface().map_err(|_| {
                    let _ = frame.Close();
                    WgcCaptureError::Lost
                })?;
                let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|_| {
                    let _ = frame.Close();
                    WgcCaptureError::Lost
                })?;
                let tex: ID3D11Texture2D = access.GetInterface().map_err(|_| {
                    let _ = frame.Close();
                    WgcCaptureError::Lost
                })?;

                let mut desc = D3D11_TEXTURE2D_DESC::default();
                tex.GetDesc(&mut desc);
                if desc.Width < self.width
                    || desc.Height < self.height
                    || (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                        && desc.Format != DXGI_FORMAT_B8G8R8X8_UNORM)
                {
                    let _ = frame.Close();
                    return Err(WgcCaptureError::Lost);
                }

                if desc.Width == self.width && desc.Height == self.height {
                    self.context.CopyResource(&self.staging, &tex);
                } else {
                    let src_box = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: self.width,
                        bottom: self.height,
                        back: 1,
                    };
                    self.context.CopySubresourceRegion(
                        &self.staging,
                        0,
                        0,
                        0,
                        0,
                        &tex,
                        0,
                        Some(&src_box),
                    );
                }

                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                if self
                    .context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .is_err()
                {
                    let _ = frame.Close();
                    return Err(WgcCaptureError::Lost);
                }

                let row_bytes = (self.width as usize) * 4;
                let height_usize = self.height as usize;
                let pitch = mapped.RowPitch as usize;
                let src_base = mapped.pData as *const u8;

                if self.last_raw.len() != row_bytes * height_usize {
                    self.last_raw.resize(row_bytes * height_usize, 0);
                }

                for y in 0..height_usize {
                    let src = std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes);
                    let dst = &mut self.last_raw[y * row_bytes..(y + 1) * row_bytes];
                    dst.copy_from_slice(src);
                }

                self.context.Unmap(&self.staging, 0);
                // 必须在 Map + Unmap 完成 GPU 拷贝后再 Close 归还帧缓冲池
                let _ = frame.Close();
                self.has_frame = true;
                let now = Instant::now();
                self.last_fresh_frame_at = now;
                self.last_probe_at = now;
                self.last_gdi_probe_hash = None;
            }
        } else {
            // 无新帧到达时检查 D3D11 设备是否发生 TDR / 驱动重置
            unsafe {
                if self.device.GetDeviceRemovedReason().is_err() {
                    return Err(WgcCaptureError::Lost);
                }
            }
        }

        if !self.has_frame {
            return Ok(false);
        }
        out_buf.clear();
        out_buf.extend_from_slice(&self.last_raw);
        Ok(true)
    }

    fn needs_stall_probe(&self) -> bool {
        self.has_frame
            && self.last_fresh_frame_at.elapsed() >= Duration::from_millis(1100)
            && self.last_probe_at.elapsed() >= Duration::from_millis(900)
    }

    fn seed_initial_frame(&mut self, bgra: &[u8]) {
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if bgra.len() == expected {
            self.last_raw.clear();
            self.last_raw.extend_from_slice(bgra);
            self.has_frame = true;
            let now = Instant::now();
            self.last_fresh_frame_at = now;
            self.last_probe_at = now;
            self.last_gdi_probe_hash = None;
        }
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        let _ = self.frame_pool.RemoveFrameArrived(self.arrived_token);
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

enum DxgiCaptureError {
    FormatUnsupported,
    Lost,
}

/// DXGI 桌面复制高速采集器（用于不支持 WGC 的旧版 Windows 回退）
struct DxgiCapturer {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    last_raw: Vec<u8>,
    has_frame: bool,
}

impl DxgiCapturer {
    fn new(mon: &MonitorDescriptor) -> Result<Self, String> {
        unsafe {
            let factory: IDXGIFactory1 =
                CreateDXGIFactory1().map_err(|e| format!("CreateDXGIFactory1 失败: {e}"))?;

            let mut adapter_idx = 0;
            while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
                adapter_idx += 1;
                let mut output_idx = 0;
                while let Ok(output) = adapter.EnumOutputs(output_idx) {
                    output_idx += 1;
                    if let Ok(desc) = output.GetDesc() {
                        let rc = desc.DesktopCoordinates;
                        if rc.left == mon.left
                            && rc.top == mon.top
                            && (rc.right - rc.left) as u32 == mon.width
                            && (rc.bottom - rc.top) as u32 == mon.height
                        {
                            let mut device: Option<ID3D11Device> = None;
                            let mut context: Option<ID3D11DeviceContext> = None;
                            D3D11CreateDevice(
                                &adapter,
                                D3D_DRIVER_TYPE_UNKNOWN,
                                HMODULE::default(),
                                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                None,
                                D3D11_SDK_VERSION,
                                Some(&mut device),
                                None,
                                Some(&mut context),
                            )
                            .map_err(|e| format!("D3D11CreateDevice 失败: {e}"))?;

                            let device = device.ok_or("D3D11Device 为空")?;
                            let context = context.ok_or("D3D11DeviceContext 为空")?;
                            let output1: IDXGIOutput1 = output
                                .cast()
                                .map_err(|e| format!("IDXGIOutput1 转换失败: {e}"))?;
                            let dupl = output1
                                .DuplicateOutput(&device)
                                .map_err(|e| format!("DuplicateOutput 失败: {e}"))?;

                            let tex_desc = D3D11_TEXTURE2D_DESC {
                                Width: mon.width,
                                Height: mon.height,
                                MipLevels: 1,
                                ArraySize: 1,
                                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                                SampleDesc: DXGI_SAMPLE_DESC {
                                    Count: 1,
                                    Quality: 0,
                                },
                                Usage: D3D11_USAGE_STAGING,
                                BindFlags: 0,
                                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                                MiscFlags: 0,
                            };

                            let mut staging: Option<ID3D11Texture2D> = None;
                            device
                                .CreateTexture2D(&tex_desc, None, Some(&mut staging))
                                .map_err(|e| format!("创建 Staging 纹理失败: {e}"))?;
                            let staging = staging.ok_or("Staging 纹理为空")?;

                            return Ok(Self {
                                _device: device,
                                context,
                                dupl,
                                staging,
                                width: mon.width,
                                height: mon.height,
                                last_raw: vec![0u8; (mon.width * mon.height * 4) as usize],
                                has_frame: false,
                            });
                        }
                    }
                }
            }
            Err("未匹配到对应显示器的 DXGI 输出".into())
        }
    }

    fn try_acquire_desktop_frame(&mut self, wait_ms: u32) -> Result<bool, DxgiCaptureError> {
        unsafe {
            let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource: Option<IDXGIResource> = None;

            match self
                .dupl
                .AcquireNextFrame(wait_ms, &mut frame_info, &mut resource)
            {
                Ok(()) => {
                    // 关键修复：当仅硬件鼠标移动/变形而桌面未重绘时，AcquireNextFrame 仍返回 Ok(())，
                    // 但此时 LastPresentTime == 0，ppDesktopResource 内容为空（全黑）！
                    // 必须立即 ReleaseFrame 并保留上一帧有效桌面缓存，绝不可拷贝空纹理导致黑屏闪烁。
                    if frame_info.LastPresentTime == 0 {
                        let _ = self.dupl.ReleaseFrame();
                        return Ok(false);
                    }

                    let Some(res) = resource else {
                        let _ = self.dupl.ReleaseFrame();
                        return Ok(false);
                    };

                    let tex: ID3D11Texture2D = match res.cast() {
                        Ok(t) => t,
                        Err(_) => {
                            let _ = self.dupl.ReleaseFrame();
                            return Err(DxgiCaptureError::Lost);
                        }
                    };

                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    tex.GetDesc(&mut desc);
                    if desc.Width != self.width
                        || desc.Height != self.height
                        || (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
                            && desc.Format != DXGI_FORMAT_B8G8R8X8_UNORM)
                    {
                        let _ = self.dupl.ReleaseFrame();
                        return Err(DxgiCaptureError::FormatUnsupported);
                    }

                    // 关键防闪烁修复：CopyResource 仅向用户态命令缓冲录制异步拷贝指令，
                    // 必须在 Map 刷新命令缓冲并等待 GPU 完成拷贝 + Unmap 之后再调用 ReleaseFrame()！
                    self.context.CopyResource(&self.staging, &tex);

                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    if self
                        .context
                        .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .is_err()
                    {
                        let _ = self.dupl.ReleaseFrame();
                        return Err(DxgiCaptureError::Lost);
                    }

                    let width_usize = self.width as usize;
                    let height_usize = self.height as usize;
                    let row_bytes = width_usize * 4;
                    let pitch = mapped.RowPitch as usize;
                    let src_base = mapped.pData as *const u8;

                    if self.last_raw.len() != row_bytes * height_usize {
                        self.last_raw.resize(row_bytes * height_usize, 0);
                    }

                    for y in 0..height_usize {
                        let src = std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes);
                        let dst = &mut self.last_raw[y * row_bytes..(y + 1) * row_bytes];
                        dst.copy_from_slice(src);
                    }

                    self.context.Unmap(&self.staging, 0);
                    let _ = self.dupl.ReleaseFrame();
                    self.has_frame = true;
                    Ok(true)
                }
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(false),
                Err(_) => Err(DxgiCaptureError::Lost),
            }
        }
    }

    fn capture_bgra(&mut self, out_buf: &mut Vec<u8>) -> Result<bool, DxgiCaptureError> {
        let wait_ms = if self.has_frame { 8 } else { 25 };
        let _ = self.try_acquire_desktop_frame(wait_ms)?;
        // 零等待排空鼠标事件之后或采样间隔内紧随到达的最新桌面帧（最多追赶 2 帧防高刷阻塞），确保动画过渡紧跟最新合成态
        for _ in 0..2 {
            if !self.try_acquire_desktop_frame(0)? {
                break;
            }
        }
        if !self.has_frame {
            return Ok(false);
        }
        out_buf.clear();
        out_buf.extend_from_slice(&self.last_raw);
        Ok(true)
    }

    /// 当刚连上且远端桌面完全静止时，用 GDI 首帧初始化缓存，避免销毁重建 DXGI
    fn seed_initial_frame(&mut self, bgra: &[u8]) {
        let expected = (self.width as usize) * (self.height as usize) * 4;
        if bgra.len() == expected {
            self.last_raw.clear();
            self.last_raw.extend_from_slice(bgra);
            self.has_frame = true;
        }
    }
}

/// GDI BitBlt 稳定兜底采集器（兼容虚拟机、HDR 色调映射、远程桌面会话、UAC 切换后恢复）
struct GdiCapturer {
    mem_dc: HDC,
    dib: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *mut u8,
    width: u32,
    height: u32,
}

impl GdiCapturer {
    fn new(width: u32, height: u32) -> Result<Self, String> {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err("GetDC(None) 失败".into());
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            ReleaseDC(None, screen_dc);
            if mem_dc.is_invalid() {
                return Err("CreateCompatibleDC 失败".into());
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width as i32,
                    biHeight: -(height as i32), // 顶向下负高度，免垂直翻转
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits_ptr: *mut c_void = null_mut();
            let dib = CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
                .map_err(|e| {
                    let _ = DeleteDC(mem_dc);
                    format!("CreateDIBSection 失败: {e}")
                })?;

            if dib.is_invalid() || bits_ptr.is_null() {
                let _ = DeleteDC(mem_dc);
                return Err("CreateDIBSection 返回空指针".into());
            }

            let old_obj = SelectObject(mem_dc, dib);
            Ok(Self {
                mem_dc,
                dib,
                old_obj,
                bits_ptr: bits_ptr as *mut u8,
                width,
                height,
            })
        }
    }

    fn capture_bgra(
        &mut self,
        mon: &MonitorDescriptor,
        out_buf: &mut Vec<u8>,
    ) -> Result<(), String> {
        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err("获取屏幕 DC 失败".into());
            }
            let res = BitBlt(
                self.mem_dc,
                0,
                0,
                self.width as i32,
                self.height as i32,
                screen_dc,
                mon.left,
                mon.top,
                SRCCOPY,
            );
            ReleaseDC(None, screen_dc);
            res.map_err(|e| format!("BitBlt 抓屏失败: {e}"))?;

            let byte_len = (self.width as usize) * (self.height as usize) * 4;
            let slice = std::slice::from_raw_parts(self.bits_ptr, byte_len);
            out_buf.clear();
            out_buf.extend_from_slice(slice);
            Ok(())
        }
    }
}

impl Drop for GdiCapturer {
    fn drop(&mut self) {
        unsafe {
            let _ = SelectObject(self.mem_dc, self.old_obj);
            let _ = DeleteObject(self.dib);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

/// 自适应三级混合屏幕采集器：优先 WGC (DWM 视觉树原子合成，零图层撕裂闪烁) -> DXGI 桌面复制 -> GDI BitBlt 兜底
pub struct ScreenCapturer {
    monitor: MonitorDescriptor,
    wgc: Option<WgcCapturer>,
    wgc_unsupported: bool,
    dxgi: Option<DxgiCapturer>,
    gdi: Option<GdiCapturer>,
    dxgi_unsupported: bool,
    pub(crate) raw_bgra: Vec<u8>,
    probe_bgra: Vec<u8>,
    scaled_bgra: Vec<u8>,
    in_secure_desktop: bool,
    last_hash: u64,
    last_cursor_shape: u8,
    unchanged_ticks: u32,
    fallback_ticks: u32,
}

// 仅在独立采集阻塞线程内独占持有与调用
unsafe impl Send for ScreenCapturer {}

impl ScreenCapturer {
    pub fn new(monitor: MonitorDescriptor) -> Self {
        let wgc = WgcCapturer::new(&monitor).ok();
        let wgc_unsupported = wgc.is_none();
        let dxgi = if wgc.is_none() {
            DxgiCapturer::new(&monitor).ok()
        } else {
            None
        };
        let gdi = if wgc.is_none() && dxgi.is_none() {
            GdiCapturer::new(monitor.width, monitor.height).ok()
        } else {
            None
        };
        Self {
            raw_bgra: Vec::with_capacity((monitor.width * monitor.height * 4) as usize),
            probe_bgra: Vec::new(),
            scaled_bgra: Vec::new(),
            in_secure_desktop: false,
            monitor,
            wgc,
            wgc_unsupported,
            dxgi,
            gdi,
            dxgi_unsupported: false,
            last_hash: 0,
            last_cursor_shape: 0xFF,
            unchanged_ticks: 0,
            fallback_ticks: 0,
        }
    }

    pub fn is_in_secure_desktop(&self) -> bool {
        self.in_secure_desktop
    }

    pub fn reset_dedup(&mut self) {
        self.last_hash = 0;
        self.last_cursor_shape = 0xFF;
    }

    #[cfg(test)]
    pub(crate) fn active_backend_name(&self) -> &'static str {
        if self.wgc.is_some() {
            "wgc"
        } else if self.dxgi.is_some() {
            "dxgi"
        } else {
            "gdi"
        }
    }

    /// 捕获并编码一帧，若画面与光标形态均未变化则跳过返回 Ok(None)
    pub fn capture_and_encode(
        &mut self,
        quality: u8,
        scale_percent: u8,
        force_keyframe_interval: u32,
    ) -> Result<Option<EncodedFrameResult>, String> {
        let mut captured = false;
        let mut need_wgc_seed = false;
        let mut need_dxgi_seed = false;

        // 实时检测远端是否切入了 Windows UAC 权限确认弹窗或锁屏安全桌面 (Winlogon)：
        // 修复 WGC 模式下进入 UAC 安全桌面后仍死循环输出旧缓存帧 `last_raw` 导致画面假死且无安全桌面提示的问题。
        let desktop_blocked = matches!(
            crate::win_privilege::is_input_desktop_accessible(),
            Some(false)
        );

        if desktop_blocked {
            self.wgc = None;
            self.dxgi = None;
            self.gdi = None;
            if !self.in_secure_desktop {
                self.in_secure_desktop = true;
                self.reset_dedup();
            }
        } else {
            if self.in_secure_desktop {
                // 刚从 UAC 安全桌面或锁屏切回正常桌面：立即重建硬件采集器，零延迟恢复画面
                self.in_secure_desktop = false;
                self.fallback_ticks = 0;
                self.reset_dedup();
                if !self.wgc_unsupported {
                    self.wgc = WgcCapturer::new(&self.monitor).ok();
                }
                if self.wgc.is_none() && !self.dxgi_unsupported {
                    self.dxgi = DxgiCapturer::new(&self.monitor).ok();
                }
            } else if self.wgc.is_none() && self.dxgi.is_none() {
                // 若此前因分辨率变更或显卡重置临时降级，每过 90 帧尝试恢复硬件采集器
                self.fallback_ticks = self.fallback_ticks.wrapping_add(1);
                if self.fallback_ticks % 90 == 0 {
                    if !self.wgc_unsupported {
                        self.wgc = WgcCapturer::new(&self.monitor).ok();
                    }
                    if self.wgc.is_none() && !self.dxgi_unsupported {
                        self.dxgi = DxgiCapturer::new(&self.monitor).ok();
                    }
                }
            }

            if let Some(wgc) = self.wgc.as_mut() {
                match wgc.capture_bgra(&mut self.raw_bgra) {
                    Ok(true) => {
                        captured = true;
                        // WGC 帧池静默停摆自愈巡检：若超过 1.1s 未收到新帧，用轻量 GDI 采样对比两次真实桌面哈希，
                        // 一旦确认桌面实际已变化而 WGC 未推送帧，立即输出最新 GDI 画面并无缝重建 WGC 会话。
                        if wgc.needs_stall_probe() {
                            wgc.last_probe_at = Instant::now();
                            if self.gdi.is_none() {
                                self.gdi =
                                    GdiCapturer::new(self.monitor.width, self.monitor.height).ok();
                            }
                            let mut wgc_stalled = false;
                            let mut gdi_failed = false;
                            if let Some(gdi) = self.gdi.as_mut() {
                                if gdi.capture_bgra(&self.monitor, &mut self.probe_bgra).is_ok() {
                                    let gh = xxh3_64(&self.probe_bgra);
                                    if let Some(prev_gh) = wgc.last_gdi_probe_hash {
                                        if prev_gh != gh {
                                            wgc_stalled = true;
                                        }
                                    } else {
                                        wgc.last_gdi_probe_hash = Some(gh);
                                    }
                                } else {
                                    gdi_failed = true;
                                }
                            }
                            if gdi_failed {
                                self.gdi = None;
                                self.wgc = None;
                                captured = false;
                            } else if wgc_stalled {
                                std::mem::swap(&mut self.raw_bgra, &mut self.probe_bgra);
                                self.wgc = WgcCapturer::new(&self.monitor).ok();
                                if let Some(new_wgc) = self.wgc.as_mut() {
                                    new_wgc.seed_initial_frame(&self.raw_bgra);
                                }
                            }
                        }
                    }
                    Ok(false) => {
                        need_wgc_seed = true;
                    }
                    Err(WgcCaptureError::Lost) => {
                        self.wgc = None;
                    }
                }
            }

            if !captured && self.wgc.is_none() {
                if let Some(dxgi) = self.dxgi.as_mut() {
                    match dxgi.capture_bgra(&mut self.raw_bgra) {
                        Ok(true) => captured = true,
                        Ok(false) => {
                            // DXGI 实例健康，仅因静态桌面尚未产生首帧增量，保留 DXGI 并用 GDI 填充首帧缓存
                            need_dxgi_seed = true;
                        }
                        Err(DxgiCaptureError::FormatUnsupported) => {
                            // 如 HDR 开启导致纹理非 BGRA8，当前显示器固定走 GDI 色调映射，不再反复重建 DXGI
                            self.dxgi = None;
                            self.dxgi_unsupported = true;
                        }
                        Err(DxgiCaptureError::Lost) => {
                            // DXGI 会话切换失效（如锁屏/分辨率变化/UAC），临时降级到 GDI
                            self.dxgi = None;
                        }
                    }
                }
            }

            if !captured {
                if self.gdi.is_none() {
                    self.gdi = GdiCapturer::new(self.monitor.width, self.monitor.height).ok();
                }
                if let Some(gdi) = self.gdi.as_mut() {
                    if gdi.capture_bgra(&self.monitor, &mut self.raw_bgra).is_ok() {
                        captured = true;
                        if need_wgc_seed {
                            if let Some(wgc) = self.wgc.as_mut() {
                                wgc.seed_initial_frame(&self.raw_bgra);
                            }
                        }
                        if need_dxgi_seed {
                            if let Some(dxgi) = self.dxgi.as_mut() {
                                dxgi.seed_initial_frame(&self.raw_bgra);
                            }
                        }
                    } else {
                        self.gdi = None;
                    }
                }
            }

            self.in_secure_desktop = !captured;
        }

        // 若当前处于 Windows 锁屏 (Winlogon) / UAC 安全桌面 / 无桌面后台会话，生成深色安全桌面占位帧维持连接不断流
        let (src_w, src_h, (cursor_x_norm, cursor_y_norm, cursor_shape)) = if captured {
            (
                self.monitor.width,
                self.monitor.height,
                get_cursor_state(&self.monitor),
            )
        } else {
            let fw = 640u32;
            let fh = 360u32;
            render_secure_desktop_placeholder(&mut self.raw_bgra, fw as usize, fh as usize, true);
            (fw, fh, (0xFFFF, 0xFFFF, 0))
        };

        let scale = scale_percent.clamp(35, 100) as u32;
        let (target_w, target_h, encode_slice): (u32, u32, &[u8]) =
            if scale == 100 || src_w <= 640 {
                (src_w, src_h, &self.raw_bgra)
            } else {
                let dst_w = ((src_w * scale) / 100).max(320) & !1;
                let dst_h = ((src_h * scale) / 100).max(200) & !1;
                downscale_bgra_fast(
                    &self.raw_bgra,
                    src_w as usize,
                    src_h as usize,
                    &mut self.scaled_bgra,
                    dst_w as usize,
                    dst_h as usize,
                );
                (dst_w, dst_h, &self.scaled_bgra)
            };

        let hash = xxh3_64(encode_slice);
        let shape_changed = cursor_shape != self.last_cursor_shape;
        if hash == self.last_hash
            && !shape_changed
            && self.unchanged_ticks < force_keyframe_interval
        {
            self.unchanged_ticks += 1;
            return Ok(None);
        }
        self.last_hash = hash;
        self.last_cursor_shape = cursor_shape;
        self.unchanged_ticks = 0;

        let mut jpeg = Vec::with_capacity((target_w * target_h / 6) as usize);
        let encoder = Encoder::new(&mut jpeg, quality.clamp(25, 95));
        encoder
            .encode(
                encode_slice,
                target_w as u16,
                target_h as u16,
                ColorType::Bgra,
            )
            .map_err(|e| format!("JPEG 编码失败: {e}"))?;

        Ok(Some(EncodedFrameResult {
            width: target_w as u16,
            height: target_h as u16,
            cursor_x_norm,
            cursor_y_norm,
            cursor_shape,
            jpeg,
        }))
    }
}
} // mod win_impl

#[cfg(windows)]
pub use win_impl::{enumerate_monitors, init_dpi_awareness, ScreenCapturer};

#[cfg(not(windows))]
mod unix_impl {
    use super::*;
    #[cfg(not(target_os = "macos"))]
    use enigo::{Enigo, Mouse, Settings};
    use xcap::Monitor;

    #[cfg(target_os = "macos")]
    mod mac_cg_capture {
        use core::ffi::c_void;
        use core_foundation::{
            base::TCFType,
            data::{CFData, CFDataRef},
        };
        use core_graphics::{
            event::CGEvent,
            event_source::{CGEventSource, CGEventSourceStateID},
            geometry::CGRect,
        };
        use jpeg_encoder::ColorType;

        const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
        const K_CG_NULL_WINDOW_ID: u32 = 0;
        const K_CG_WINDOW_IMAGE_DEFAULT: u32 = 0;

        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGDisplayCreateImage(display_id: u32) -> *const c_void;
            fn CGDisplayBounds(display_id: u32) -> CGRect;
            fn CGWindowListCreateImage(
                screen_bounds: CGRect,
                list_option: u32,
                window_id: u32,
                image_option: u32,
            ) -> *const c_void;
            fn CGImageGetWidth(image: *const c_void) -> usize;
            fn CGImageGetHeight(image: *const c_void) -> usize;
            fn CGImageGetBitsPerPixel(image: *const c_void) -> usize;
            fn CGImageGetBytesPerRow(image: *const c_void) -> usize;
            fn CGImageGetBitmapInfo(image: *const c_void) -> u32;
            fn CGImageGetDataProvider(image: *const c_void) -> *const c_void;
            fn CGDataProviderCopyData(provider: *const c_void) -> CFDataRef;
            fn CGImageRelease(image: *const c_void);
        }

        struct CgImageGuard(*const c_void);
        impl Drop for CgImageGuard {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { CGImageRelease(self.0) };
                }
            }
        }

        /// 纯线程安全 CoreGraphics 读取光标全局逻辑点坐标（无需调用 AppKit NSEvent，且不触发辅助功能权限弹窗）
        pub fn read_global_cursor_point() -> Option<(i32, i32)> {
            let src = CGEventSource::new(CGEventSourceStateID::CombinedSessionState).ok()?;
            let ev = CGEvent::new(src).ok()?;
            let pt = ev.location();
            Some((pt.x.round() as i32, pt.y.round() as i32))
        }

        /// 直接采集 WindowServer 合成完毕的显示器原子帧缓冲 (`CGDisplayCreateImage`)，
        /// 消除 `xcap` 使用 `CGWindowListOption::OptionAll` 软件重合成离屏/程序坞弹起过渡图层时的单帧闪烁，
        /// 并直接复用硬件原生 BGRA 通道布局实现零通道翻转拷贝。
        pub fn capture_display_into(
            display_id: u32,
            dst: &mut Vec<u8>,
        ) -> Option<(u32, u32, ColorType)> {
            unsafe {
                let mut img_ptr = CGDisplayCreateImage(display_id);
                if img_ptr.is_null() {
                    let bounds = CGDisplayBounds(display_id);
                    img_ptr = CGWindowListCreateImage(
                        bounds,
                        K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY,
                        K_CG_NULL_WINDOW_ID,
                        K_CG_WINDOW_IMAGE_DEFAULT,
                    );
                }
                if img_ptr.is_null() {
                    return None;
                }
                let _guard = CgImageGuard(img_ptr);

                let width = CGImageGetWidth(img_ptr);
                let height = CGImageGetHeight(img_ptr);
                let bpp = CGImageGetBitsPerPixel(img_ptr);
                let bytes_per_row = CGImageGetBytesPerRow(img_ptr);
                let row_bytes = width.checked_mul(4)?;
                if width <= 1 || height <= 1 || bpp != 32 || bytes_per_row < row_bytes {
                    return None;
                }

                let provider = CGImageGetDataProvider(img_ptr);
                if provider.is_null() {
                    return None;
                }
                let cf_data_ref = CGDataProviderCopyData(provider);
                if cf_data_ref.is_null() {
                    return None;
                }
                let cf_data = CFData::wrap_under_create_rule(cf_data_ref);
                let src_bytes = cf_data.bytes();
                let min_src_len = bytes_per_row
                    .checked_mul(height.saturating_sub(1))?
                    .checked_add(row_bytes)?;
                if src_bytes.len() < min_src_len {
                    return None;
                }

                let needed = row_bytes.checked_mul(height)?;
                dst.resize(needed, 0);
                if bytes_per_row == row_bytes {
                    dst.copy_from_slice(&src_bytes[..needed]);
                } else {
                    for y in 0..height {
                        let s_off = y * bytes_per_row;
                        let d_off = y * row_bytes;
                        dst[d_off..d_off + row_bytes]
                            .copy_from_slice(&src_bytes[s_off..s_off + row_bytes]);
                    }
                }

                let bitmap_info = CGImageGetBitmapInfo(img_ptr);
                let byte_order = bitmap_info & 0x7000;
                let alpha_info = bitmap_info & 0x1F;
                // Little-endian 32-bit + PremultipliedFirst(2)/First(4)/NoneSkipFirst(6) 内存中即为 B,G,R,A
                let color_type = if byte_order == 0x2000 && matches!(alpha_info, 2 | 4 | 6) {
                    ColorType::Bgra
                } else {
                    ColorType::Rgba
                };

                Some((width as u32, height as u32, color_type))
            }
        }
    }

    pub fn init_dpi_awareness() {}

    fn monitor_geometry(m: &Monitor) -> (i32, i32, u32, u32) {
        #[cfg(target_os = "macos")]
        {
            // macOS 下 CGDisplayBounds 与 CGEvent 鼠标注入均使用逻辑坐标点 (Points)
            let left = m.x().unwrap_or(0);
            let top = m.y().unwrap_or(0);
            let width = m.width().unwrap_or(1920).max(1);
            let height = m.height().unwrap_or(1080).max(1);
            (left, top, width, height)
        }
        #[cfg(not(target_os = "macos"))]
        {
            // Linux X11 下 xcap 将坐标除以了 scale_factor，而 XTest 键鼠注入使用原始物理像素坐标，此处还原为物理像素
            let sf = m.scale_factor().unwrap_or(1.0);
            let sf = if sf.is_finite() && sf > 0.1 { sf } else { 1.0 };
            let left = ((m.x().unwrap_or(0) as f32) * sf).round() as i32;
            let top = ((m.y().unwrap_or(0) as f32) * sf).round() as i32;
            let width = (((m.width().unwrap_or(1920) as f32) * sf).round() as u32).max(1);
            let height = (((m.height().unwrap_or(1080) as f32) * sf).round() as u32).max(1);
            (left, top, width, height)
        }
    }

    fn monitor_raw_name(m: &Monitor) -> String {
        #[cfg(target_os = "macos")]
        {
            // 使用纯 CoreGraphics 线程安全的 name()，避免在后台线程访问 AppKit NSScreen
            m.name().unwrap_or_else(|_| "Display".to_string())
        }
        #[cfg(not(target_os = "macos"))]
        {
            m.friendly_name()
                .or_else(|_| m.name())
                .unwrap_or_else(|_| "Display".to_string())
        }
    }

    pub fn enumerate_monitors() -> Vec<MonitorDescriptor> {
        let raw_list = Monitor::all().unwrap_or_default();
        let mut list: Vec<MonitorDescriptor> = raw_list
            .iter()
            .map(|m| {
                let (left, top, width, height) = monitor_geometry(m);
                let is_primary = m.is_primary().unwrap_or(false);
                let dev_name = monitor_raw_name(m);
                MonitorDescriptor {
                    index: 0,
                    name: if is_primary {
                        format!("主显示器 ({width}×{height})")
                    } else {
                        format!("{dev_name} ({width}×{height})")
                    },
                    width,
                    height,
                    left,
                    top,
                    is_primary,
                }
            })
            .collect();

        list.sort_by(|a, b| b.is_primary.cmp(&a.is_primary).then(a.left.cmp(&b.left)));
        for (idx, m) in list.iter_mut().enumerate() {
            m.index = idx;
            if !m.is_primary {
                m.name = format!("显示器 {} ({}×{})", idx + 1, m.width, m.height);
            }
        }
        list
    }

    fn find_matching_xcap_monitor(target: &MonitorDescriptor) -> Option<Monitor> {
        let mut all = Monitor::all().ok()?;
        if all.is_empty() {
            return None;
        }
        if let Some(pos) = all.iter().position(|m| {
            let (l, t, w, h) = monitor_geometry(m);
            l == target.left && t == target.top && w == target.width && h == target.height
        }) {
            return Some(all.swap_remove(pos));
        }

        all.sort_by(|a, b| {
            let pa = a.is_primary().unwrap_or(false);
            let pb = b.is_primary().unwrap_or(false);
            let (la, _, _, _) = monitor_geometry(a);
            let (lb, _, _, _) = monitor_geometry(b);
            pb.cmp(&pa).then(la.cmp(&lb))
        });

        if target.index < all.len() {
            Some(all.swap_remove(target.index))
        } else {
            all.into_iter().next()
        }
    }

    /// macOS / Linux 跨平台屏幕采集器（macOS: CoreGraphics 原子帧缓冲采集；Linux: X11 / Wayland）
    pub struct ScreenCapturer {
        monitor: MonitorDescriptor,
        xcap_mon: Option<Monitor>,
        #[cfg(not(target_os = "macos"))]
        cursor_reader: Option<Enigo>,
        pub(crate) raw_bgra: Vec<u8>,
        scaled_rgba: Vec<u8>,
        has_valid_frame: bool,
        consecutive_failures: u32,
        last_hash: u64,
        unchanged_ticks: u32,
        retry_ticks: u32,
    }

    unsafe impl Send for ScreenCapturer {}

    impl ScreenCapturer {
        pub fn new(monitor: MonitorDescriptor) -> Self {
            let xcap_mon = find_matching_xcap_monitor(&monitor);
            #[cfg(not(target_os = "macos"))]
            let cursor_reader = Enigo::new(&Settings {
                open_prompt_to_get_permissions: false,
                ..Settings::default()
            })
            .ok();
            Self {
                raw_bgra: Vec::new(),
                scaled_rgba: Vec::new(),
                has_valid_frame: false,
                consecutive_failures: 0,
                monitor,
                xcap_mon,
                #[cfg(not(target_os = "macos"))]
                cursor_reader,
                last_hash: 0,
                unchanged_ticks: 0,
                retry_ticks: 0,
            }
        }

        pub fn is_in_secure_desktop(&self) -> bool {
            false
        }

        pub fn reset_dedup(&mut self) {
            self.last_hash = 0;
        }

        fn read_cursor_norm(&self) -> (u16, u16) {
            #[cfg(target_os = "macos")]
            let global_pt = mac_cg_capture::read_global_cursor_point();

            #[cfg(not(target_os = "macos"))]
            let global_pt = self
                .cursor_reader
                .as_ref()
                .and_then(|enigo| enigo.location().ok());

            if let Some((gx, gy)) = global_pt {
                let rx = gx - self.monitor.left;
                let ry = gy - self.monitor.top;
                if rx >= 0
                    && ry >= 0
                    && rx < self.monitor.width as i32
                    && ry < self.monitor.height as i32
                {
                    let nx = ((rx as u64 * 65535) / (self.monitor.width.max(1) as u64)).min(65534)
                        as u16;
                    let ny = ((ry as u64 * 65535) / (self.monitor.height.max(1) as u64)).min(65534)
                        as u16;
                    return (nx, ny);
                }
            }
            (0xFFFF, 0xFFFF)
        }

        pub fn capture_and_encode(
            &mut self,
            quality: u8,
            scale_percent: u8,
            force_keyframe_interval: u32,
        ) -> Result<Option<EncodedFrameResult>, String> {
            if self.xcap_mon.is_none() {
                self.retry_ticks = self.retry_ticks.wrapping_add(1);
                let retry_stride = if self.has_valid_frame { 4 } else { 60 };
                if self.retry_ticks % retry_stride == 1 {
                    self.xcap_mon = find_matching_xcap_monitor(&self.monitor);
                }
            }

            let mut captured_frame: Option<(u32, u32, ColorType)> = None;
            if let Some(mon) = self.xcap_mon.as_ref() {
                #[cfg(target_os = "macos")]
                {
                    if let Ok(display_id) = mon.id() {
                        if let Some((w, h, ct)) =
                            mac_cg_capture::capture_display_into(display_id, &mut self.raw_bgra)
                        {
                            captured_frame = Some((w, h, ct));
                        } else {
                            self.xcap_mon = None;
                        }
                    } else {
                        self.xcap_mon = None;
                    }
                }

                #[cfg(not(target_os = "macos"))]
                {
                    match mon.capture_image() {
                        Ok(img) if img.width() > 1 && img.height() > 1 => {
                            let w = img.width();
                            let h = img.height();
                            self.raw_bgra = img.into_raw();
                            captured_frame = Some((w, h, ColorType::Rgba));
                        }
                        _ => {
                            self.xcap_mon = None;
                        }
                    }
                }
            }

            // 防闪保护：若此前已正常采集过桌面帧，偶发 1~44 帧瞬时重排失败（如 macOS 程序坞动画、工作区切换）时
            // 直接保持上一有效帧返回 Ok(None)，严禁立刻下发 640×360 占位帧触发客户端 Canvas 分辨率跳变黑闪！
            let (src_w, src_h, color_type, (cursor_x_norm, cursor_y_norm)) =
                if let Some((w, h, ct)) = captured_frame {
                    self.has_valid_frame = true;
                    self.consecutive_failures = 0;
                    (w, h, ct, self.read_cursor_norm())
                } else {
                    self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                    if self.has_valid_frame && self.consecutive_failures < 45 {
                        return Ok(None);
                    }
                    let fw = 640u32;
                    let fh = 360u32;
                    render_secure_desktop_placeholder(
                        &mut self.raw_bgra,
                        fw as usize,
                        fh as usize,
                        false,
                    );
                    (fw, fh, ColorType::Rgba, (0xFFFF, 0xFFFF))
                };

            let scale = scale_percent.clamp(35, 100) as u32;
            let (target_w, target_h, encode_slice): (u32, u32, &[u8]) =
                if scale == 100 || src_w <= 640 {
                    (src_w, src_h, &self.raw_bgra)
                } else {
                    let dst_w = ((src_w * scale) / 100).max(320) & !1;
                    let dst_h = ((src_h * scale) / 100).max(200) & !1;
                    downscale_bgra_fast(
                        &self.raw_bgra,
                        src_w as usize,
                        src_h as usize,
                        &mut self.scaled_rgba,
                        dst_w as usize,
                        dst_h as usize,
                    );
                    (dst_w, dst_h, &self.scaled_rgba)
                };

            let hash = xxh3_64(encode_slice);
            if hash == self.last_hash && self.unchanged_ticks < force_keyframe_interval {
                self.unchanged_ticks += 1;
                return Ok(None);
            }
            self.last_hash = hash;
            self.unchanged_ticks = 0;

            let mut jpeg = Vec::with_capacity((target_w * target_h / 6) as usize);
            let encoder = Encoder::new(&mut jpeg, quality.clamp(25, 95));
            encoder
                .encode(
                    encode_slice,
                    target_w as u16,
                    target_h as u16,
                    color_type,
                )
                .map_err(|e| format!("JPEG 编码失败: {e}"))?;

            Ok(Some(EncodedFrameResult {
                width: target_w as u16,
                height: target_h as u16,
                cursor_x_norm,
                cursor_y_norm,
                cursor_shape: 0,
                jpeg,
            }))
        }
    }
}

#[cfg(not(windows))]
pub use unix_impl::{enumerate_monitors, init_dpi_awareness, ScreenCapturer};

/// 快速整数 2x2 采样缩放 BGRA 帧（兼顾高分辨率 4K 下画质清晰度与极低 CPU 开销）
fn downscale_bgra_fast(
    src: &[u8],
    src_w: usize,
    src_h: usize,
    dst: &mut Vec<u8>,
    dst_w: usize,
    dst_h: usize,
) {
    let needed = dst_w * dst_h * 4;
    if dst.len() != needed {
        dst.resize(needed, 255);
    }

    for dy in 0..dst_h {
        let sy0 = (dy * src_h) / dst_h;
        let sy1 = (sy0 + 1).min(src_h - 1);
        let row0 = sy0 * src_w * 4;
        let row1 = sy1 * src_w * 4;
        let drow = dy * dst_w * 4;

        for dx in 0..dst_w {
            let sx0 = (dx * src_w) / dst_w;
            let sx1 = (sx0 + 1).min(src_w - 1);

            let p00 = row0 + sx0 * 4;
            let p10 = row0 + sx1 * 4;
            let p01 = row1 + sx0 * 4;
            let p11 = row1 + sx1 * 4;

            let out = drow + dx * 4;
            dst[out] = ((src[p00] as u16 + src[p10] as u16 + src[p01] as u16 + src[p11] as u16)
                >> 2) as u8;
            dst[out + 1] = ((src[p00 + 1] as u16
                + src[p10 + 1] as u16
                + src[p01 + 1] as u16
                + src[p11 + 1] as u16)
                >> 2) as u8;
            dst[out + 2] = ((src[p00 + 2] as u16
                + src[p10 + 2] as u16
                + src[p01 + 2] as u16
                + src[p11 + 2] as u16)
                >> 2) as u8;
            dst[out + 3] = 255;
        }
    }
}

/// 当被控端处于锁屏 / UAC 安全桌面 / macOS 未开启录屏权限时，绘制深蓝渐变提示背景帧
fn render_secure_desktop_placeholder(buf: &mut Vec<u8>, w: usize, h: usize, bgra_order: bool) {
    let needed = w * h * 4;
    if buf.len() != needed {
        buf.resize(needed, 255);
    }
    for y in 0..h {
        let row = y * w * 4;
        let b = (24 + (y * 22) / h) as u8;
        let g = (15 + (y * 14) / h) as u8;
        let r = (10 + (y * 8) / h) as u8;
        let (c0, c2) = if bgra_order { (b, r) } else { (r, b) };
        for x in 0..w {
            let i = row + x * 4;
            buf[i] = c0;
            buf[i + 1] = g;
            buf[i + 2] = c2;
            buf[i + 3] = 255;
        }
    }
    // 中央高亮青色安全框指示条
    let cx0 = w / 2 - 70;
    let cx1 = w / 2 + 70;
    let cy0 = h / 2 - 4;
    let cy1 = h / 2 + 4;
    let (bar0, bar2) = if bgra_order { (233, 14) } else { (14, 233) };
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            let i = (y * w + x) * 4;
            buf[i] = bar0;
            buf[i + 1] = 165;
            buf[i + 2] = bar2;
            buf[i + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_dxgi_and_hybrid_never_emit_empty_black_frame() {
        init_dpi_awareness();
        let monitors = enumerate_monitors();
        assert!(!monitors.is_empty());
        let mut cap = ScreenCapturer::new(monitors[0].clone());
        #[cfg(windows)]
        println!("Active Windows screen capture backend: {}", cap.active_backend_name());

        for i in 0..10 {
            // 强制每帧编码（force_keyframe_interval = 0）以检验连续采样期间不会出现全黑空纹理帧
            let res = cap
                .capture_and_encode(75, 75, 0)
                .expect("连续抓屏编码不应报错")
                .expect("force_keyframe_interval=0 应始终产出帧");
            assert!(res.jpeg.len() > 200, "第 {i} 帧 JPEG 长度异常");

            // 检查原始采集缓冲区非全零纯黑
            let non_zero_pixels = cap
                .raw_bgra
                .chunks_exact(4)
                .step_by(64)
                .filter(|px| px[0] > 0 || px[1] > 0 || px[2] > 0)
                .count();
            assert!(
                non_zero_pixels > 0,
                "第 {i} 帧捕获到了全黑空纹理缓冲区（LastPresentTime==0 回归故障）"
            );
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
    }
}
