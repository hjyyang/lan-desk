//! Windows 管理员权限（UIPI 高完整性级别）、安全桌面检测与平滑提权重启工具模块。
//!
//! 背景说明：
//! Windows Vista+ 启用了 UIPI（用户界面特权隔离）：若被控端以普通中完整性级别 (Medium IL) 运行，
//! 一旦远端桌面打开并激活任何管理员高完整性窗口（如 `本地组策略编辑器 gpedit.msc`、`任务管理器`、
//! `注册表编辑器`、驱动安装程序、`Clash Verge` 服务模式等），内核 `win32k` 会直接拦截 `SendInput`
//! 返回 0 (`ERROR_ACCESS_DENIED`)，导致远端键鼠彻底卡死无响应。

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Duration;
    use windows::core::{w, PCWSTR};
    use xxhash_rust::xxh3::xxh3_64;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, HWND};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, DESKTOP_SWITCHDESKTOP, DESKTOP_WRITEOBJECTS,
        UOI_NAME,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject, PROCESS_SYNCHRONIZE,
    };
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::{
        ChangeWindowMessageFilterEx, MSGFLT_ALLOW, SW_SHOWNORMAL, WM_COPYDATA, WM_DROPFILES,
    };

    const WM_COPYGLOBALDATA: u32 = 0x0049;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const FIREWALL_CACHE_HEADER: &str = "LANDESK_FW_V1";

    fn firewall_marker_path() -> PathBuf {
        let base = std::env::var_os("ProgramData")
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from("."));
        let dir = base.join("LANDesk");
        let _ = fs::create_dir_all(&dir);
        dir.join("firewall_authorized_v1.txt")
    }

    /// 在绑定 41234/41235 端口前自动静默确保 Windows Defender 防火墙已放行当前程序路径与服务端口（覆盖专用/公用/域全部网络）：
    /// - 仅在当前具备管理员权限时执行；
    /// - 已授权过的 `.exe` 路径通过本地标记文件微秒级跳过，不重复拉起子进程；
    /// - 彻底消除安装或在线升级重启后弹出系统防火墙网络询问导致无人值守机器离线失联的问题。
    pub fn ensure_windows_firewall_rules() {
        if cfg!(test) || !is_running_as_admin() {
            return;
        }
        let Ok(exe_path) = std::env::current_exe() else {
            return;
        };
        let exe_str = exe_path.to_string_lossy().to_string();
        if exe_str.is_empty() || exe_str.contains('"') {
            return;
        }
        let exe_norm = exe_str.to_lowercase();
        if exe_norm.contains("\\target\\debug\\build\\") {
            return;
        }

        let marker = firewall_marker_path();
        let existing = fs::read_to_string(&marker).unwrap_or_default();
        let has_header = existing.lines().any(|l| l.trim() == FIREWALL_CACHE_HEADER);
        if has_header && existing.lines().any(|l| l.trim() == exe_norm) {
            return;
        }

        let path_tag = format!("{:08x}", xxh3_64(exe_norm.as_bytes()) as u32);
        let tcp_app_rule = format!("LAN Desk App TCP ({path_tag})");
        let udp_app_rule = format!("LAN Desk App UDP ({path_tag})");
        let udp_port_rule = "LAN Desk Discovery (UDP 41234)";
        let tcp_port_rule = "LAN Desk Service (TCP 41235-41245)";

        let mut cmds: Vec<String> = Vec::new();
        if !has_header {
            cmds.push(format!(
                "netsh advfirewall firewall delete rule name=\"{udp_port_rule}\" >nul 2>&1"
            ));
            cmds.push(format!(
                "netsh advfirewall firewall add rule name=\"{udp_port_rule}\" dir=in action=allow protocol=UDP localport=41234 enable=yes profile=any >nul 2>&1"
            ));
            cmds.push(format!(
                "netsh advfirewall firewall delete rule name=\"{tcp_port_rule}\" >nul 2>&1"
            ));
            cmds.push(format!(
                "netsh advfirewall firewall add rule name=\"{tcp_port_rule}\" dir=in action=allow protocol=TCP localport=41235-41245 enable=yes profile=any >nul 2>&1"
            ));
        }

        cmds.push(format!(
            "netsh advfirewall firewall delete rule name=\"{tcp_app_rule}\" >nul 2>&1"
        ));
        cmds.push(format!(
            "netsh advfirewall firewall add rule name=\"{tcp_app_rule}\" dir=in action=allow protocol=TCP program=\"{exe_str}\" enable=yes profile=any >nul 2>&1"
        ));
        cmds.push(format!(
            "netsh advfirewall firewall delete rule name=\"{udp_app_rule}\" >nul 2>&1"
        ));
        cmds.push(format!(
            "netsh advfirewall firewall add rule name=\"{udp_app_rule}\" dir=in action=allow protocol=UDP program=\"{exe_str}\" enable=yes profile=any >nul 2>&1"
        ));

        let joined = cmds.join(" & ");
        let status = Command::new("cmd")
            .args(["/C", &joined])
            .creation_flags(CREATE_NO_WINDOW)
            .status();

        if let Ok(st) = status {
            if st.success() {
                let mut lines: Vec<String> = if has_header {
                    existing
                        .lines()
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                } else {
                    vec![FIREWALL_CACHE_HEADER.to_string()]
                };
                if !lines.iter().any(|l| l == &exe_norm) {
                    lines.push(exe_norm);
                }
                // 控制缓存记录条数上限，避免极端频繁更换目录后无限增长
                if lines.len() > 33 {
                    let keep_tail = lines.split_off(lines.len() - 32);
                    lines = std::iter::once(FIREWALL_CACHE_HEADER.to_string())
                        .chain(keep_tail)
                        .collect();
                }
                let _ = fs::write(&marker, lines.join("\n") + "\n");
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 检测当前进程是否已具备管理员高完整性权限 (Elevated High / System IL)
    pub fn is_running_as_admin() -> bool {
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
                return false;
            }
            let mut elevation = TOKEN_ELEVATION::default();
            let mut ret_len = 0u32;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut ret_len,
            )
            .is_ok();
            let _ = CloseHandle(token);
            ok && elevation.TokenIsElevated != 0
        }
    }

    /// 检测当前 Windows 活动输入桌面是否为普通交互桌面（而非 `Winlogon` UAC 权限确认安全桌面或锁屏桌面）：
    /// - `Some(true)`：正常交互桌面（`Default`），可正常抓屏与注入键鼠；
    /// - `Some(false)`：当前处于 UAC 弹窗安全桌面或锁屏界面（`Winlogon` / `ERROR_ACCESS_DENIED`）；
    /// - `None`：当前处于无交互桌面的后台 CI / 服务会话（不误判为 UAC 锁屏）。
    pub fn is_input_desktop_accessible() -> Option<bool> {
        unsafe {
            match OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(
                    DESKTOP_READOBJECTS.0 | DESKTOP_WRITEOBJECTS.0 | DESKTOP_SWITCHDESKTOP.0,
                ),
            ) {
                Ok(hdesk) if !hdesk.is_invalid() => {
                    let mut name_buf = [0u16; 64];
                    let mut needed = 0u32;
                    let ok = GetUserObjectInformationW(
                        HANDLE(hdesk.0),
                        UOI_NAME,
                        Some(name_buf.as_mut_ptr().cast()),
                        (name_buf.len() * 2) as u32,
                        Some(&mut needed),
                    )
                    .is_ok();
                    let _ = CloseDesktop(hdesk);
                    if !ok {
                        return Some(true);
                    }
                    let nul = name_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(name_buf.len());
                    let name = String::from_utf16_lossy(&name_buf[..nul]);
                    Some(!name.eq_ignore_ascii_case("Winlogon"))
                }
                Ok(_) => Some(false),
                Err(_) => {
                    let err = GetLastError();
                    if err == ERROR_ACCESS_DENIED {
                        Some(false)
                    } else {
                        None
                    }
                }
            }
        }
    }

    /// 允许管理员权限运行的窗口接收来自普通资源管理器 (Medium IL) 的文件拖拽消息
    pub fn allow_elevated_drag_drop_messages(raw_hwnd: isize) {
        if raw_hwnd == 0 {
            return;
        }
        unsafe {
            let hwnd = HWND(raw_hwnd as *mut c_void);
            for msg in [WM_DROPFILES, WM_COPYDATA, WM_COPYGLOBALDATA] {
                let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
            }
        }
    }

    /// 若命令行携带 `--wait-prev-pid <pid>`，等待旧非提权实例退出释放 41234/41235 主端口后再继续初始化
    pub fn wait_for_previous_pid_if_requested() {
        let args: Vec<String> = std::env::args().collect();
        for win in args.windows(2) {
            if win[0] == "--wait-prev-pid" {
                if let Ok(pid) = win[1].parse::<u32>() {
                    if pid > 0 && pid != std::process::id() {
                        unsafe {
                            if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                                if !handle.is_invalid() {
                                    let _ = WaitForSingleObject(handle, 4000);
                                    let _ = CloseHandle(handle);
                                }
                            }
                        }
                        // 留出短暂内核套接字回收缓冲，确保新管理员实例稳定绑定主端口 41235
                        std::thread::sleep(Duration::from_millis(120));
                    }
                }
                break;
            }
        }
    }

    fn quote_win_arg(arg: &str) -> String {
        if arg.is_empty() {
            return "\"\"".to_string();
        }
        if !arg.contains([' ', '\t', '"']) {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        for ch in arg.chars() {
            if ch == '"' {
                out.push_str("\\\"");
            } else {
                out.push(ch);
            }
        }
        out.push('"');
        out
    }

    /// 通过 Windows 标准 UAC (`ShellExecuteW` + `"runas"`) 拉起管理员权限的新实例
    pub fn spawn_elevated_self(wait_current_pid: bool) -> Result<(), String> {
        let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
        let mut forwarded: Vec<String> = Vec::new();
        let raw_args: Vec<String> = std::env::args().skip(1).collect();
        let mut idx = 0;
        while idx < raw_args.len() {
            let a = &raw_args[idx];
            if a == "--wait-prev-pid" {
                idx += 2;
                continue;
            }
            if a == "--no-elevate" {
                idx += 1;
                continue;
            }
            forwarded.push(quote_win_arg(a));
            idx += 1;
        }
        forwarded.push("--no-elevate".to_string());
        if wait_current_pid {
            forwarded.push("--wait-prev-pid".to_string());
            forwarded.push(std::process::id().to_string());
        }

        let params_str = forwarded.join(" ");
        let exe_w = to_wide(&exe.to_string_lossy());
        let params_w = to_wide(&params_str);
        let dir_w = exe
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_string_lossy()
            .to_string();
        let dir_w = to_wide(&dir_w);

        let ret = unsafe {
            ShellExecuteW(
                HWND::default(),
                w!("runas"),
                PCWSTR(exe_w.as_ptr()),
                PCWSTR(params_w.as_ptr()),
                PCWSTR(dir_w.as_ptr()),
                SW_SHOWNORMAL,
            )
        };

        if (ret.0 as isize) > 32 {
            Ok(())
        } else {
            Err("未授予管理员权限（已取消 UAC 授权或系统策略受限）".to_string())
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn is_running_as_admin() -> bool {
        true
    }

    #[allow(dead_code)]
    pub fn is_input_desktop_accessible() -> Option<bool> {
        Some(true)
    }

    #[allow(dead_code)]
    pub fn allow_elevated_drag_drop_messages(_raw_hwnd: isize) {}

    pub fn wait_for_previous_pid_if_requested() {}

    pub fn ensure_windows_firewall_rules() {}

    pub fn spawn_elevated_self(_wait_current_pid: bool) -> Result<(), String> {
        Err("当前操作系统无需 Windows UAC 提权".to_string())
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_win_privilege_queries_safe() {
        let _admin = is_running_as_admin();
        let desk = is_input_desktop_accessible();
        // 在正常交互会话或无头测试环境中调用不应崩溃，且不应误报 Some(false) 阻断抓屏测试
        assert_ne!(desk, Some(false));
    }
}
