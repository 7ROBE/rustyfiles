//! Native pure-Rust system utilities (`rf-win`, Milestone 8):
//! - **About Windows (`winver`):** OS edition, version, build + UBR, registered owner/org, CPU,
//!   GPU, RAM, uptime, and one-click formatted spec copy.
//! - **Environment Variables Editor:** reads/writes User (`HKCU\Environment`) and System
//!   (`HKLM\...\Environment`) variables preserving `REG_SZ` vs `REG_EXPAND_SZ`, splits/joins
//!   `Path` lists cleanly, elevates via `reg.exe` when writing System vars without admin rights,
//!   and broadcasts `WM_SETTINGCHANGE("Environment")`.

use std::path::PathBuf;

/// Live Windows + hardware + shell metadata for the HyperGlass About Windows (`winver`) dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemAbout {
    pub os_name: String,
    pub display_version: String,
    pub build_full: String,
    pub edition: String,
    pub owner: String,
    pub organization: String,
    pub computer_name: String,
    pub user_name: String,
    pub cpu: String,
    pub gpu: String,
    pub total_ram_bytes: u64,
    pub uptime_secs: u64,
    pub shell_active: bool,
}

/// Formats uptime cleanly as `2d 4h 15m` or `42m`. Pure.
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// Formats RAM size cleanly in GiB (e.g. `31.8 GB`). Pure.
pub fn format_ram_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

/// Produces a clean clipboard-ready summary for the "Copy specs" button. Pure.
pub fn format_about_summary(a: &SystemAbout, app_version: &str) -> String {
    let mut lines = vec![
        format!("OS: {} {} (Build {})", a.os_name, a.display_version, a.build_full),
        format!("Device: {} ({})", a.computer_name, a.user_name),
    ];
    if !a.cpu.is_empty() {
        lines.push(format!("CPU: {}", a.cpu));
    }
    if !a.gpu.is_empty() {
        lines.push(format!("GPU: {}", a.gpu));
    }
    if a.total_ram_bytes > 0 {
        lines.push(format!("RAM: {}", format_ram_gb(a.total_ram_bytes)));
    }
    lines.push(format!("Uptime: {}", format_uptime(a.uptime_secs)));
    lines.push(format!(
        "Shell: rustyfiles {app_version} ({})",
        if a.shell_active { "Shell Mode" } else { "Beside Explorer" }
    ));
    lines.join("\r\n")
}

/// Reads OS, CPU, GPU, RAM, and uptime info (blocking Win32/registry — call off UI thread).
pub fn read_system_about() -> SystemAbout {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut out = SystemAbout {
        computer_name: std::env::var("COMPUTERNAME").unwrap_or_default(),
        user_name: std::env::var("USERNAME").unwrap_or_default(),
        uptime_secs: unsafe { GetTickCount64() } / 1000,
        shell_active: !crate::shell_switch::explorer_is_shell(),
        ..Default::default()
    };

    if let Ok(k) = windows_registry::LOCAL_MACHINE.open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion") {
        let mut prod = k.get_string("ProductName").unwrap_or_else(|_| "Windows".into());
        let build_str = k.get_string("CurrentBuildNumber").unwrap_or_default();
        let build_num: u32 = build_str.parse().unwrap_or(0);
        // Windows 11 still stores "Windows 10 ..." in ProductName for legacy app compatibility.
        if build_num >= 22000 && prod.starts_with("Windows 10") {
            prod = prod.replacen("Windows 10", "Windows 11", 1);
        }
        let ubr = k.get_u32("UBR").unwrap_or(0);
        out.os_name = prod;
        out.display_version = k.get_string("DisplayVersion").or_else(|_| k.get_string("ReleaseId")).unwrap_or_default();
        out.build_full = if ubr > 0 { format!("{build_str}.{ubr}") } else { build_str };
        out.edition = k.get_string("EditionID").unwrap_or_default();
        out.owner = k.get_string("RegisteredOwner").unwrap_or_default();
        out.organization = k.get_string("RegisteredOrganization").unwrap_or_default();
    }

    if let Ok(k) = windows_registry::LOCAL_MACHINE.open(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") {
        out.cpu = k.get_string("ProcessorNameString").unwrap_or_default().trim().to_string();
    }

    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
        out.total_ram_bytes = ms.ullTotalPhys;
    }

    if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
        for i in 0..4 {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            if let Ok(desc) = unsafe { adapter.GetDesc1() } {
                let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
                if !name.is_empty() && !name.contains("Microsoft Basic Render") {
                    out.gpu = name;
                    break;
                }
            }
        }
    }

    out
}

/// Which Windows environment variable scope is being viewed or edited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvScope {
    User,
    System,
}

/// One environment variable row from the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvEntry {
    pub name: String,
    pub value: String,
    pub expandable: bool,
}

/// Splits a `;`-separated `PATH`-style value into non-empty trimmed segments. Pure.
pub fn split_path_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Joins path list entries back into a `;`-separated Windows `Path` value. Pure.
pub fn join_path_list(entries: &[String]) -> String {
    entries
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(";")
}

/// Expands `%VAR%` references inside a PATH entry to check whether the target directory exists.
pub fn path_entry_exists(entry: &str) -> bool {
    let expanded = crate::localized::expand_env(entry.trim());
    PathBuf::from(expanded).exists()
}

const USER_ENV_SUBKEY: &str = "Environment";
const SYSTEM_ENV_SUBKEY: &str = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";

/// Reads all environment variables in `scope`, sorted case-insensitively by name. Blocking.
pub fn list_env(scope: EnvScope) -> anyhow::Result<Vec<EnvEntry>> {
    use windows::Win32::Foundation::ERROR_NO_MORE_ITEMS;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
        RegCloseKey, RegEnumValueW, RegOpenKeyExW,
    };
    use windows::core::{PCWSTR, PWSTR};

    let (root, sub) = match scope {
        EnvScope::User => (HKEY_CURRENT_USER, USER_ENV_SUBKEY),
        EnvScope::System => (HKEY_LOCAL_MACHINE, SYSTEM_ENV_SUBKEY),
    };
    let sub_w = crate::wide::wide(sub);
    let mut hkey = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_READ, &mut hkey) };
    if rc.0 != 0 {
        anyhow::bail!("Could not open environment registry key (error {})", rc.0);
    }

    let mut out = Vec::new();
    let mut idx = 0u32;
    let mut name_buf = vec![0u16; 512];
    let mut data_buf = vec![0u8; 32_768];
    loop {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut ty = 0u32;
        let r = unsafe {
            RegEnumValueW(
                hkey,
                idx,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                Some(&mut ty),
                Some(data_buf.as_mut_ptr()),
                Some(&mut data_len),
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        idx += 1;
        if r.0 != 0 {
            continue;
        }
        let vtype = REG_VALUE_TYPE(ty);
        if vtype != REG_SZ && vtype != REG_EXPAND_SZ {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        let words: Vec<u16> = data_buf[..data_len as usize]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
        let value = String::from_utf16_lossy(&words[..end]);
        out.push(EnvEntry {
            name,
            value,
            expandable: vtype == REG_EXPAND_SZ,
        });
    }
    let _ = unsafe { RegCloseKey(hkey) };
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    Ok(out)
}

/// Sets or updates an environment variable and broadcasts `WM_SETTINGCHANGE("Environment")`.
/// For `EnvScope::System`, falls back to elevated `reg.exe add` if non-elevated.
pub fn set_env(scope: EnvScope, name: &str, value: &str, expandable: bool) -> anyhow::Result<()> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_EXPAND_SZ, REG_SZ,
        RegCloseKey, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::PCWSTR;

    let name = name.trim();
    if name.is_empty() || name.contains('=') {
        anyhow::bail!("Invalid environment variable name");
    }
    let use_expand = expandable || value.contains('%');
    let (root, sub) = match scope {
        EnvScope::User => (HKEY_CURRENT_USER, USER_ENV_SUBKEY),
        EnvScope::System => (HKEY_LOCAL_MACHINE, SYSTEM_ENV_SUBKEY),
    };
    let sub_w = crate::wide::wide(sub);
    let mut hkey = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_SET_VALUE, &mut hkey) };
    if rc.0 == 0 {
        let name_w = crate::wide::wide(name);
        let val_w = crate::wide::wide(value);
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(val_w.as_ptr().cast::<u8>(), val_w.len() * 2) };
        let ty = if use_expand { REG_EXPAND_SZ } else { REG_SZ };
        let wr = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), Some(0), ty, Some(bytes)) };
        let _ = unsafe { RegCloseKey(hkey) };
        if wr.0 != 0 {
            anyhow::bail!("Failed to write environment variable (error {})", wr.0);
        }
        broadcast_env_change();
        return Ok(());
    }
    if scope == EnvScope::System {
        let reg_ty = if use_expand { "REG_EXPAND_SZ" } else { "REG_SZ" };
        let key_path = format!(r"HKLM\{SYSTEM_ENV_SUBKEY}");
        let escaped_val = value.replace('"', r#"\""#);
        let params = format!("add \"{key_path}\" /v \"{name}\" /t {reg_ty} /d \"{escaped_val}\" /f");
        run_elevated_reg(&params)?;
        broadcast_env_change();
        return Ok(());
    }
    anyhow::bail!("Could not open environment registry key for writing (error {})", rc.0)
}

/// Deletes an environment variable and broadcasts `WM_SETTINGCHANGE("Environment")`.
pub fn delete_env(scope: EnvScope, name: &str) -> anyhow::Result<()> {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW,
    };
    use windows::core::PCWSTR;

    let name = name.trim();
    if name.is_empty() {
        anyhow::bail!("Invalid environment variable name");
    }
    let (root, sub) = match scope {
        EnvScope::User => (HKEY_CURRENT_USER, USER_ENV_SUBKEY),
        EnvScope::System => (HKEY_LOCAL_MACHINE, SYSTEM_ENV_SUBKEY),
    };
    let sub_w = crate::wide::wide(sub);
    let mut hkey = HKEY::default();
    let rc = unsafe { RegOpenKeyExW(root, PCWSTR(sub_w.as_ptr()), Some(0), KEY_SET_VALUE, &mut hkey) };
    if rc.0 == 0 {
        let name_w = crate::wide::wide(name);
        let dr = unsafe { RegDeleteValueW(hkey, PCWSTR(name_w.as_ptr())) };
        let _ = unsafe { RegCloseKey(hkey) };
        if dr.0 != 0 {
            anyhow::bail!("Failed to delete environment variable (error {})", dr.0);
        }
        broadcast_env_change();
        return Ok(());
    }
    if scope == EnvScope::System {
        let key_path = format!(r"HKLM\{SYSTEM_ENV_SUBKEY}");
        let params = format!("delete \"{key_path}\" /v \"{name}\" /f");
        run_elevated_reg(&params)?;
        broadcast_env_change();
        return Ok(());
    }
    anyhow::bail!("Could not open environment registry key for deletion (error {})", rc.0)
}

fn run_elevated_reg(params: &str) -> anyhow::Result<()> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let reg_exe = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\reg.exe");
    let exe_w = crate::wide::wide(&reg_exe);
    let params_w = crate::wide::wide(params);
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_w.as_ptr()),
        lpParameters: PCWSTR(params_w.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut sei) }.map_err(|e| anyhow::anyhow!("Elevation cancelled or failed: {e}"))?;
    let proc = sei.hProcess;
    if !proc.is_invalid() {
        unsafe { WaitForSingleObject(proc, INFINITE) };
        let mut exit_code = 1u32;
        let _ = unsafe { GetExitCodeProcess(proc, &mut exit_code) };
        let _ = unsafe { CloseHandle(proc) };
        if exit_code != 0 {
            anyhow::bail!("reg.exe exited with code {exit_code}");
        }
    }
    Ok(())
}

/// Notifies all top-level Windows processes that environment variables changed.
pub fn broadcast_env_change() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};

    let env_w = crate::wide::wide("Environment");
    let mut result = 0usize;
    let _ = unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(env_w.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1500,
            Some(&mut result),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_list_roundtrips_cleanly() {
        let raw = r"C:\Windows\System32; ; C:\Tools\bin ;";
        let split = split_path_list(raw);
        assert_eq!(split, vec![r"C:\Windows\System32", r"C:\Tools\bin"]);
        assert_eq!(join_path_list(&split), r"C:\Windows\System32;C:\Tools\bin");
    }

    #[test]
    fn uptime_and_about_summary_format_cleanly() {
        assert_eq!(format_uptime(90061), "1d 1h 1m");
        assert_eq!(format_uptime(3660), "1h 1m");
        assert_eq!(format_uptime(120), "2m");
        let a = SystemAbout {
            os_name: "Windows 11 Pro".into(),
            display_version: "26H2".into(),
            build_full: "26300.10253".into(),
            computer_name: "PC".into(),
            user_name: "User".into(),
            cpu: "Core i5".into(),
            gpu: "RX 9060 XT".into(),
            total_ram_bytes: 32 * 1024 * 1024 * 1024,
            uptime_secs: 3600,
            shell_active: true,
            ..Default::default()
        };
        let s = format_about_summary(&a, "1.3.5");
        assert!(s.contains("Windows 11 Pro 26H2 (Build 26300.10253)"));
        assert!(s.contains("Shell Mode"));
    }
}
