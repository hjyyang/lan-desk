use std::path::PathBuf;

pub const AUTOSTART_ARG: &str = "--autostart";

/// 判断当前进程是否由系统开机自启动拉起
pub fn is_autostart_launch() -> bool {
    std::env::args().any(|a| a == AUTOSTART_ARG)
}

/// 获取用于写入系统自启动项的可执行文件真实路径
fn resolve_executable_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    {
        // Linux AppImage 运行时 current_exe() 指向 /tmp/.mount_xxx 临时挂载目录，必须优先使用 APPIMAGE 环境变量中的真实文件路径
        if let Some(appimage) = std::env::var_os("APPIMAGE") {
            let p = PathBuf::from(appimage);
            if !p.as_os_str().is_empty() && p.exists() {
                return Ok(p);
            }
        }
    }

    std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))
}

/// 查询当前系统是否已启用开机自启动
pub fn is_autostart_enabled() -> bool {
    platform::is_enabled()
}

/// 开启或关闭系统开机自启动，返回设置后的真实状态
pub fn set_autostart_enabled(enabled: bool) -> Result<bool, String> {
    let exe = resolve_executable_path()?;
    platform::set_enabled(enabled, &exe)?;
    Ok(platform::is_enabled())
}

/// 若用户已开启开机自启动，但程序移动了位置或覆盖升级了新版文件名，则在启动时自动刷新自启动路径
pub fn sync_autostart_path_if_enabled() {
    if !platform::is_enabled() {
        return;
    }
    if let Ok(exe) = resolve_executable_path() {
        let _ = platform::sync_if_needed(&exe);
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::AUTOSTART_ARG;
    use crate::win_privilege::is_running_as_admin;
    use std::fs;
    use std::os::windows::process::CommandExt;
    use std::path::Path;
    use std::process::Command;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
        RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ,
        REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE,
    };

    const RUN_KEY_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const APPROVED_KEY_PATH: &str =
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    const VALUE_NAME: &str = "LANDesk";
    const SCHTASK_NAME: &str = "LANDesk_Autostart";
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn xml_escape(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    /// 构建 Windows 计划任务 XML：支持笔记本电池供电启动、无 72 小时超时强杀限制、
    /// 登录时以最高管理员权限 (`HighestAvailable`) 静默在交互桌面运行（零 UAC 弹窗，可远控组策略/任务管理器）。
    fn build_schtask_xml(exe: &Path) -> String {
        let exe_escaped = xml_escape(&exe.to_string_lossy());
        let work_dir = exe
            .parent()
            .map(|p| xml_escape(&p.to_string_lossy()))
            .unwrap_or_default();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\n\
<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\r\n\
  <Triggers>\r\n\
    <LogonTrigger>\r\n\
      <Enabled>true</Enabled>\r\n\
    </LogonTrigger>\r\n\
  </Triggers>\r\n\
  <Principals>\r\n\
    <Principal id=\"Author\">\r\n\
      <LogonType>InteractiveToken</LogonType>\r\n\
      <RunLevel>HighestAvailable</RunLevel>\r\n\
    </Principal>\r\n\
  </Principals>\r\n\
  <Settings>\r\n\
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>\r\n\
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>\r\n\
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>\r\n\
    <AllowHardTerminate>true</AllowHardTerminate>\r\n\
    <StartWhenAvailable>true</StartWhenAvailable>\r\n\
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>\r\n\
    <AllowStartOnDemand>true</AllowStartOnDemand>\r\n\
    <Enabled>true</Enabled>\r\n\
    <Hidden>false</Hidden>\r\n\
    <RunOnlyIfIdle>false</RunOnlyIfIdle>\r\n\
    <WakeToRun>false</WakeToRun>\r\n\
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>\r\n\
    <Priority>6</Priority>\r\n\
  </Settings>\r\n\
  <Actions Context=\"Author\">\r\n\
    <Exec>\r\n\
      <Command>\"{exe_escaped}\"</Command>\r\n\
      <Arguments>{AUTOSTART_ARG}</Arguments>\r\n\
      <WorkingDirectory>{work_dir}</WorkingDirectory>\r\n\
    </Exec>\r\n\
  </Actions>\r\n\
</Task>\r\n"
        )
    }

    fn query_schtask_xml() -> Option<String> {
        let out = Command::new("schtasks")
            .args(["/Query", "/TN", SCHTASK_NAME, "/XML"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(String::from_utf8_lossy(&out.stdout).to_string())
    }

    fn is_schtask_enabled() -> bool {
        let Some(xml) = query_schtask_xml() else {
            return false;
        };
        !xml.contains("<Enabled>false</Enabled>")
    }

    fn create_or_update_admin_schtask(exe: &Path) -> Result<(), String> {
        let xml_utf8 = build_schtask_xml(exe);
        // schtasks /XML 标准要求 UTF-16 LE BOM 编码，兼容含中文路径的用户名或目录
        let mut utf16_bytes: Vec<u8> = Vec::with_capacity(2 + xml_utf8.len() * 2);
        utf16_bytes.extend_from_slice(&[0xFF, 0xFE]);
        for code in xml_utf8.encode_utf16() {
            utf16_bytes.extend_from_slice(&code.to_le_bytes());
        }

        let tmp_xml = std::env::temp_dir().join(format!(
            "landesk_autostart_{}.xml",
            std::process::id()
        ));
        fs::write(&tmp_xml, &utf16_bytes)
            .map_err(|e| format!("写入自启动任务临时配置失败: {e}"))?;

        let out = Command::new("schtasks")
            .args([
                "/Create",
                "/F",
                "/TN",
                SCHTASK_NAME,
                "/XML",
                &tmp_xml.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = fs::remove_file(&tmp_xml);

        let out = out.map_err(|e| format!("调用 schtasks 创建高权限自启动任务失败: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "创建计划任务失败 (状态码 {:?})",
                out.status.code()
            ))
        }
    }

    fn delete_admin_schtask_quiet() {
        let _ = Command::new("schtasks")
            .args(["/Delete", "/F", "/TN", SCHTASK_NAME])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn format_run_command(exe: &Path) -> String {
        format!("\"{}\" {}", exe.to_string_lossy(), AUTOSTART_ARG)
    }

    pub(super) fn read_hkcu_string(subkey: &str, value_name: &str) -> Option<String> {
        let subkey_w = to_wide(subkey);
        let val_w = to_wide(value_name);
        let mut hkey = HKEY::default();

        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if status != ERROR_SUCCESS {
            return None;
        }
        let _guard = RegKeyGuard(hkey);

        let mut reg_type = REG_VALUE_TYPE::default();
        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut reg_type),
                None,
                Some(&mut byte_len),
            )
        };
        if q1 != ERROR_SUCCESS
            || (reg_type != REG_SZ && reg_type != REG_EXPAND_SZ)
            || byte_len < 2
        {
            return None;
        }

        let u16_len = (byte_len as usize + 1) / 2;
        let mut buf = vec![0u16; u16_len];
        let mut actual_bytes = (u16_len * 2) as u32;
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                Some(&mut reg_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut actual_bytes),
            )
        };
        if q2 != ERROR_SUCCESS {
            return None;
        }

        let valid_u16 = (actual_bytes as usize) / 2;
        let slice = &buf[..valid_u16];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..end]))
    }

    /// 检查是否被用户在 Windows「任务管理器 -> 启动应用」中手动禁用
    pub(super) fn is_startup_approved_disabled(approved_subkey: &str, value_name: &str) -> bool {
        let subkey_w = to_wide(approved_subkey);
        let val_w = to_wide(value_name);
        let mut hkey = HKEY::default();

        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if status != ERROR_SUCCESS {
            return false;
        }
        let _guard = RegKeyGuard(hkey);

        let mut byte_len: u32 = 0;
        let q1 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                None,
                None,
                Some(&mut byte_len),
            )
        };
        if q1 != ERROR_SUCCESS || byte_len == 0 {
            return false;
        }

        let mut buf = vec![0u8; byte_len as usize];
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(val_w.as_ptr()),
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut byte_len),
            )
        };
        if q2 != ERROR_SUCCESS || buf.is_empty() {
            return false;
        }

        // Windows StartupApproved 首字节最低位为 1（如 0x01 / 0x03 / 0x07）代表该启动项已被系统禁用
        (buf[0] & 1) != 0
    }

    fn delete_hkcu_value_quiet(subkey: &str, value_name: &str) -> Result<(), String> {
        let subkey_w = to_wide(subkey);
        let val_w = to_wide(value_name);
        let mut hkey = HKEY::default();

        let open_status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_w.as_ptr()),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            )
        };
        if open_status == ERROR_FILE_NOT_FOUND || open_status == ERROR_PATH_NOT_FOUND {
            return Ok(());
        }
        if open_status != ERROR_SUCCESS {
            return Err(format!("打开注册表项失败 (错误码 {})", open_status.0));
        }
        let _guard = RegKeyGuard(hkey);

        let del_status = unsafe { RegDeleteValueW(hkey, PCWSTR(val_w.as_ptr())) };
        if del_status == ERROR_SUCCESS || del_status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("移除开机自启动注册表项失败 (错误码 {})", del_status.0))
        }
    }

    pub(super) fn is_enabled_in(
        run_subkey: &str,
        approved_subkey: &str,
        value_name: &str,
    ) -> bool {
        let Some(cmd) = read_hkcu_string(run_subkey, value_name) else {
            return false;
        };
        if cmd.trim().is_empty() {
            return false;
        }
        !is_startup_approved_disabled(approved_subkey, value_name)
    }

    pub(super) fn set_enabled_in(
        run_subkey: &str,
        approved_subkey: &str,
        value_name: &str,
        enabled: bool,
        exe: &Path,
    ) -> Result<(), String> {
        if enabled {
            let subkey_w = to_wide(run_subkey);
            let val_w = to_wide(value_name);
            let cmd = format_run_command(exe);
            let cmd_w = to_wide(&cmd);

            let mut hkey = HKEY::default();
            let create_status = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(subkey_w.as_ptr()),
                    0,
                    None,
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if create_status != ERROR_SUCCESS {
                return Err(format!(
                    "打开自启动注册表项失败 (错误码 {})",
                    create_status.0
                ));
            }
            let _guard = RegKeyGuard(hkey);

            let raw_bytes = unsafe {
                std::slice::from_raw_parts(cmd_w.as_ptr() as *const u8, cmd_w.len() * 2)
            };
            let set_status = unsafe {
                RegSetValueExW(
                    hkey,
                    PCWSTR(val_w.as_ptr()),
                    0,
                    REG_SZ,
                    Some(raw_bytes),
                )
            };
            if set_status != ERROR_SUCCESS {
                return Err(format!(
                    "写入开机自启动注册表失败 (错误码 {})",
                    set_status.0
                ));
            }

            // 若用户此前在任务管理器禁用了启动项，重新在软件内开启时清除禁用标记使其立即恢复生效
            let _ = delete_hkcu_value_quiet(approved_subkey, value_name);
            Ok(())
        } else {
            delete_hkcu_value_quiet(run_subkey, value_name)?;
            let _ = delete_hkcu_value_quiet(approved_subkey, value_name);
            Ok(())
        }
    }

    pub fn is_enabled() -> bool {
        is_enabled_in(RUN_KEY_PATH, APPROVED_KEY_PATH, VALUE_NAME) || is_schtask_enabled()
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<(), String> {
        if enabled {
            // 若当前已具备管理员权限，优先注册高权限计划任务（开机静默免 UAC 弹窗启动，天然支持远控组策略/任务管理器）
            if is_running_as_admin() && create_or_update_admin_schtask(exe).is_ok() {
                let _ = delete_hkcu_value_quiet(RUN_KEY_PATH, VALUE_NAME);
                let _ = delete_hkcu_value_quiet(APPROVED_KEY_PATH, VALUE_NAME);
                return Ok(());
            }
            delete_admin_schtask_quiet();
            set_enabled_in(RUN_KEY_PATH, APPROVED_KEY_PATH, VALUE_NAME, true, exe)
        } else {
            delete_admin_schtask_quiet();
            set_enabled_in(RUN_KEY_PATH, APPROVED_KEY_PATH, VALUE_NAME, false, exe)
        }
    }

    pub fn sync_if_needed(exe: &Path) -> Result<(), String> {
        let exe_str = exe.to_string_lossy();
        if is_running_as_admin() {
            // 管理员模式下自动将旧版普通注册表自启升级为免 UAC 高权限计划任务，并在路径变更时同步刷新
            let need_update = match query_schtask_xml() {
                Some(xml) => {
                    let escaped = xml_escape(&exe_str);
                    !xml.contains(&escaped) || xml.contains("<Enabled>false</Enabled>")
                }
                None => true,
            };
            if need_update && create_or_update_admin_schtask(exe).is_ok() {
                let _ = delete_hkcu_value_quiet(RUN_KEY_PATH, VALUE_NAME);
                let _ = delete_hkcu_value_quiet(APPROVED_KEY_PATH, VALUE_NAME);
                return Ok(());
            }
        }

        if is_enabled_in(RUN_KEY_PATH, APPROVED_KEY_PATH, VALUE_NAME) {
            let expected = format_run_command(exe);
            if read_hkcu_string(RUN_KEY_PATH, VALUE_NAME).as_deref() != Some(expected.as_str()) {
                set_enabled_in(RUN_KEY_PATH, APPROVED_KEY_PATH, VALUE_NAME, true, exe)?;
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::AUTOSTART_ARG;
    use std::fs;
    use std::path::{Path, PathBuf};

    const PLIST_LABEL: &str = "com.landesk.local";

    fn plist_path() -> Result<PathBuf, String> {
        let home = dirs::home_dir().ok_or_else(|| "无法获取 macOS 用户主目录".to_string())?;
        Ok(home
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{PLIST_LABEL}.plist")))
    }

    fn xml_escape(raw: &str) -> String {
        raw.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    fn build_plist_content(exe: &Path) -> String {
        let escaped_exe = xml_escape(&exe.to_string_lossy());
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{PLIST_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped_exe}</string>
    <string>{AUTOSTART_ARG}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
</dict>
</plist>
"#
        )
    }

    pub fn is_enabled() -> bool {
        let Ok(path) = plist_path() else {
            return false;
        };
        let Ok(content) = fs::read_to_string(&path) else {
            return false;
        };
        content.contains("<true/>")
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<(), String> {
        let path = plist_path()?;
        if enabled {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 LaunchAgents 目录失败: {e}"))?;
            }
            let content = build_plist_content(exe);
            fs::write(&path, content).map_err(|e| format!("写入开机自启动配置失败: {e}"))?;
        } else if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("移除开机自启动配置失败: {e}"))?;
        }
        Ok(())
    }

    pub fn sync_if_needed(exe: &Path) -> Result<(), String> {
        let path = plist_path()?;
        let expected = build_plist_content(exe);
        if fs::read_to_string(&path).ok().as_deref() != Some(expected.as_str()) {
            set_enabled(true, exe)?;
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::AUTOSTART_ARG;
    use std::fs;
    use std::path::{Path, PathBuf};

    const DESKTOP_FILE_NAME: &str = "com.landesk.local.desktop";

    fn desktop_file_path() -> Result<PathBuf, String> {
        let cfg_dir = dirs::config_dir().ok_or_else(|| "无法获取 XDG 配置目录".to_string())?;
        Ok(cfg_dir.join("autostart").join(DESKTOP_FILE_NAME))
    }

    fn escape_desktop_exec_arg(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len() + 2);
        out.push('"');
        for ch in raw.chars() {
            if matches!(ch, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(ch);
        }
        out.push('"');
        out
    }

    fn build_desktop_entry(exe: &Path) -> String {
        let escaped_exe = escape_desktop_exec_arg(&exe.to_string_lossy());
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Version=1.0\n\
             Name=LAN Desk\n\
             Comment=LAN Desk 局域网高速远程桌面\n\
             Exec={escaped_exe} {AUTOSTART_ARG}\n\
             Terminal=false\n\
             StartupNotify=false\n\
             X-GNOME-Autostart-enabled=true\n"
        )
    }

    pub fn is_enabled() -> bool {
        let Ok(path) = desktop_file_path() else {
            return false;
        };
        let Ok(content) = fs::read_to_string(&path) else {
            return false;
        };
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.eq_ignore_ascii_case("Hidden=true")
                || trimmed.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
            {
                return false;
            }
        }
        true
    }

    pub fn set_enabled(enabled: bool, exe: &Path) -> Result<(), String> {
        let path = desktop_file_path()?;
        if enabled {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("创建 autostart 目录失败: {e}"))?;
            }
            let content = build_desktop_entry(exe);
            fs::write(&path, content).map_err(|e| format!("写入自启动 desktop 文件失败: {e}"))?;
        } else if path.exists() {
            fs::remove_file(&path).map_err(|e| format!("移除自启动 desktop 文件失败: {e}"))?;
        }
        Ok(())
    }

    pub fn sync_if_needed(exe: &Path) -> Result<(), String> {
        let path = desktop_file_path()?;
        let expected = build_desktop_entry(exe);
        if fs::read_to_string(&path).ok().as_deref() != Some(expected.as_str()) {
            set_enabled(true, exe)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "windows")]
    #[test]
    fn test_windows_registry_autostart_roundtrip() {
        use uuid::Uuid;
        use windows::core::PCWSTR;
        use windows::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};

        let test_id = Uuid::new_v4();
        let base_key = format!("Software\\LANDesk_Test_{test_id}");
        let run_key = format!("{base_key}\\Run");
        let approved_key = format!("{base_key}\\Approved");
        let val_name = "LANDeskTest";
        let fake_exe = PathBuf::from(r"C:\Program Files\LAN Desk\lan-desk.exe");

        assert!(!platform::is_enabled_in(&run_key, &approved_key, val_name));

        platform::set_enabled_in(&run_key, &approved_key, val_name, true, &fake_exe)
            .expect("启用测试自启动项不应失败");
        assert!(platform::is_enabled_in(&run_key, &approved_key, val_name));
        assert_eq!(
            platform::read_hkcu_string(&run_key, val_name).as_deref(),
            Some("\"C:\\Program Files\\LAN Desk\\lan-desk.exe\" --autostart")
        );

        platform::set_enabled_in(&run_key, &approved_key, val_name, false, &fake_exe)
            .expect("关闭测试自启动项不应失败");
        assert!(!platform::is_enabled_in(&run_key, &approved_key, val_name));

        // 清理测试创建的临时空注册表项
        for k in [&run_key, &approved_key, &base_key] {
            let kw: Vec<u16> = k.encode_utf16().chain(std::iter::once(0)).collect();
            unsafe {
                let _ = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(kw.as_ptr()));
            }
        }
    }
}
