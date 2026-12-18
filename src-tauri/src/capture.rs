use crate::protocol::MonitorDescriptor;
use jpeg_encoder::{ColorType, Encoder};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::OnceLock;
use windows::core::Interface;
use windows::Win32::Foundation::{BOOL, HMODULE, LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EnumDisplayMonitors,
    GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFOEXW, SRCCOPY,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, HCURSOR, IDC_APPSTARTING, IDC_ARROW,
    IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS,
    IDC_SIZENWSE, IDC_SIZEWE, IDC_WAIT,
};
use xxhash_rust::xxh3::xxh3_64;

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

enum DxgiCaptureError {
    FormatUnsupported,
    Lost,
}

/// DXGI 桌面复制高速采集器（GPU 显存直读）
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

                    self.context.CopyResource(&self.staging, &tex);
                    let _ = self.dupl.ReleaseFrame();

                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    self.context
                        .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .map_err(|_| DxgiCaptureError::Lost)?;

                    let row_bytes = (self.width * 4) as usize;
                    let pitch = mapped.RowPitch as usize;
                    let src_base = mapped.pData as *const u8;

                    if self.last_raw.len() != row_bytes * self.height as usize {
                        self.last_raw.resize(row_bytes * self.height as usize, 0);
                    }

                    for y in 0..self.height as usize {
                        let src = std::slice::from_raw_parts(src_base.add(y * pitch), row_bytes);
                        let dst = &mut self.last_raw[y * row_bytes..(y + 1) * row_bytes];
                        dst.copy_from_slice(src);
                    }

                    self.context.Unmap(&self.staging, 0);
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
        let updated = self.try_acquire_desktop_frame(wait_ms)?;
        if !updated {
            // 若首次唤醒仅是鼠标元数据更新，紧接着零等待探测一次是否有紧随其后的桌面帧
            let _ = self.try_acquire_desktop_frame(0)?;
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

/// 自适应混合屏幕采集器：优先 DXGI GPU 桌面复制，异常时无缝切换 GDI BitBlt
pub struct ScreenCapturer {
    monitor: MonitorDescriptor,
    dxgi: Option<DxgiCapturer>,
    gdi: Option<GdiCapturer>,
    dxgi_unsupported: bool,
    raw_bgra: Vec<u8>,
    scaled_bgra: Vec<u8>,
    last_hash: u64,
    last_cursor_shape: u8,
    unchanged_ticks: u32,
    fallback_ticks: u32,
}

// 仅在独立采集阻塞线程内独占持有与调用
unsafe impl Send for ScreenCapturer {}

pub struct EncodedFrameResult {
    pub width: u16,
    pub height: u16,
    pub cursor_x_norm: u16,
    pub cursor_y_norm: u16,
    pub cursor_shape: u8,
    pub jpeg: Vec<u8>,
}

impl ScreenCapturer {
    pub fn new(monitor: MonitorDescriptor) -> Self {
        let dxgi = DxgiCapturer::new(&monitor).ok();
        let gdi = if dxgi.is_none() {
            GdiCapturer::new(monitor.width, monitor.height).ok()
        } else {
            None
        };
        Self {
            raw_bgra: Vec::with_capacity((monitor.width * monitor.height * 4) as usize),
            scaled_bgra: Vec::new(),
            monitor,
            dxgi,
            gdi,
            dxgi_unsupported: false,
            last_hash: 0,
            last_cursor_shape: 0xFF,
            unchanged_ticks: 0,
            fallback_ticks: 0,
        }
    }

    pub fn reset_dedup(&mut self) {
        self.last_hash = 0;
        self.last_cursor_shape = 0xFF;
    }

    /// 捕获并编码一帧，若画面与光标形态均未变化则跳过返回 Ok(None)
    pub fn capture_and_encode(
        &mut self,
        quality: u8,
        scale_percent: u8,
        force_keyframe_interval: u32,
    ) -> Result<Option<EncodedFrameResult>, String> {
        let mut captured = false;
        let mut need_dxgi_seed = false;

        // 若此前因锁屏/UAC 临时降级，每过 180 帧尝试恢复 DXGI GPU 硬件桌面复制
        if self.dxgi.is_none() && !self.dxgi_unsupported {
            self.fallback_ticks = self.fallback_ticks.wrapping_add(1);
            if self.fallback_ticks % 180 == 0 {
                self.dxgi = DxgiCapturer::new(&self.monitor).ok();
            }
        }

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

        if !captured {
            if self.gdi.is_none() {
                self.gdi = GdiCapturer::new(self.monitor.width, self.monitor.height).ok();
            }
            if let Some(gdi) = self.gdi.as_mut() {
                if gdi.capture_bgra(&self.monitor, &mut self.raw_bgra).is_ok() {
                    captured = true;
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
            render_secure_desktop_placeholder(&mut self.raw_bgra, fw as usize, fh as usize);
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

/// 当被控端处于锁屏 / UAC 安全桌面导致用户态无法截屏时，绘制深蓝渐变提示背景帧
fn render_secure_desktop_placeholder(buf: &mut Vec<u8>, w: usize, h: usize) {
    let needed = w * h * 4;
    if buf.len() != needed {
        buf.resize(needed, 255);
    }
    for y in 0..h {
        let row = y * w * 4;
        let b = (24 + (y * 22) / h) as u8;
        let g = (15 + (y * 14) / h) as u8;
        let r = (10 + (y * 8) / h) as u8;
        for x in 0..w {
            let i = row + x * 4;
            buf[i] = b;
            buf[i + 1] = g;
            buf[i + 2] = r;
            buf[i + 3] = 255;
        }
    }
    // 中央高亮青色安全框指示条
    let cx0 = w / 2 - 70;
    let cx1 = w / 2 + 70;
    let cy0 = h / 2 - 4;
    let cy1 = h / 2 + 4;
    for y in cy0..cy1 {
        for x in cx0..cx1 {
            let i = (y * w + x) * 4;
            buf[i] = 233;
            buf[i + 1] = 165;
            buf[i + 2] = 14;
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
