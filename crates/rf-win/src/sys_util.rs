//! Native pure-Rust system utilities (`rf-win`, Milestone 8):
//! - **About Windows (`winver`):** OS edition, version, build + UBR, registered owner/org, CPU,
//!   GPU, RAM, uptime, and one-click formatted spec copy.
//! - **Environment Variables Editor:** reads/writes User (`HKCU\Environment`) and System
//!   (`HKLM\...\Environment`) variables preserving `REG_SZ` vs `REG_EXPAND_SZ`, splits/joins
//!   `Path` lists cleanly, elevates via `reg.exe` when writing System vars without admin rights,
//!   and broadcasts `WM_SETTINGCHANGE("Environment")`.

use std::path::PathBuf;

/// One active display monitor reported in the fastfetch-style About Windows dashboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplaySpec {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub primary: bool,
}

/// One fixed local disk volume reported in the fastfetch-style About Windows dashboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskSpec {
    pub letter: char,
    pub label: String,
    pub filesystem: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
    pub used_pct: u8,
}

/// Live Windows + hardware + shell metadata for the HyperGlass About Windows (`winver`) dashboard.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemAbout {
    pub os_name: String,
    pub display_version: String,
    pub build_full: String,
    pub arch: String,
    pub edition: String,
    pub owner: String,
    pub organization: String,
    pub host_board: String,
    pub computer_name: String,
    pub user_name: String,
    pub cpu: String,
    pub cpu_threads: u32,
    pub cpu_mhz: u32,
    pub gpu: String,
    pub gpu_vram_bytes: u64,
    pub total_ram_bytes: u64,
    pub used_ram_bytes: u64,
    pub ram_used_pct: u8,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub uptime_secs: u64,
    pub displays: Vec<DisplaySpec>,
    pub disks: Vec<DiskSpec>,
    pub wm_theme: String,
    pub font_name: String,
    pub cursor_name: String,
    pub local_ip: String,
    pub locale: String,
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

/// Formats RAM size cleanly in GiB (e.g. `31.8 GiB`). Pure.
pub fn format_ram_gb(bytes: u64) -> String {
    format_bytes_iec(bytes)
}

/// Formats byte counts using IEC units (`MiB`, `GiB`, `TiB`). Pure.
pub fn format_bytes_iec(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

/// Produces a clean fastfetch-style clipboard summary for the "Copy specs" button. Pure.
pub fn format_about_summary(a: &SystemAbout, app_version: &str) -> String {
    let mut lines = vec![
        format!("{}@{}", a.user_name, a.computer_name),
        format!("OS: {} {} {}", a.os_name, a.display_version, a.arch).trim().to_string(),
        format!("Kernel: WIN32_NT 10.0.{}", a.build_full),
    ];
    if !a.host_board.is_empty() {
        lines.push(format!("Host: {}", a.host_board));
    }
    lines.push(format!("Uptime: {}", format_uptime(a.uptime_secs)));
    lines.push(format!(
        "Shell: rustyfiles {app_version} ({})",
        if a.shell_active { "Shell Mode" } else { "Beside Explorer" }
    ));
    for d in &a.displays {
        let star = if d.primary { " *" } else { "" };
        lines.push(format!(
            "Display ({}): {}x{} @ {} Hz{star}",
            d.name, d.width, d.height, d.refresh_hz
        ));
    }
    if !a.wm_theme.is_empty() {
        lines.push(format!("WM Theme: {}", a.wm_theme));
    }
    if !a.font_name.is_empty() {
        lines.push(format!("Font: {}", a.font_name));
    }
    if !a.cursor_name.is_empty() {
        lines.push(format!("Cursor: {}", a.cursor_name));
    }
    if !a.cpu.is_empty() {
        let extra = match (a.cpu_threads, a.cpu_mhz) {
            (t, m) if t > 0 && m > 0 => format!(" ({t} threads) @ {:.2} GHz", m as f64 / 1000.0),
            (t, _) if t > 0 => format!(" ({t} threads)"),
            _ => String::new(),
        };
        lines.push(format!("CPU: {}{extra}", a.cpu));
    }
    if !a.gpu.is_empty() {
        let vram = if a.gpu_vram_bytes > 0 {
            format!(" ({})", format_bytes_iec(a.gpu_vram_bytes))
        } else {
            String::new()
        };
        lines.push(format!("GPU: {}{vram}", a.gpu));
    }
    if a.total_ram_bytes > 0 {
        lines.push(format!(
            "Memory: {} / {} ({}%)",
            format_bytes_iec(a.used_ram_bytes),
            format_bytes_iec(a.total_ram_bytes),
            a.ram_used_pct
        ));
    }
    if a.swap_total_bytes > 0 {
        lines.push(format!(
            "Swap: {} / {}",
            format_bytes_iec(a.swap_used_bytes),
            format_bytes_iec(a.swap_total_bytes)
        ));
    }
    for dk in &a.disks {
        lines.push(format!(
            "Disk ({}:\\): {} / {} ({}%) - {}",
            dk.letter,
            format_bytes_iec(dk.used_bytes),
            format_bytes_iec(dk.total_bytes),
            dk.used_pct,
            dk.filesystem
        ));
    }
    if !a.local_ip.is_empty() {
        lines.push(format!("Local IP: {}", a.local_ip));
    }
    if !a.locale.is_empty() {
        lines.push(format!("Locale: {}", a.locale));
    }
    lines.join("\r\n")
}

fn query_displays() -> Vec<DisplaySpec> {
    use std::collections::HashMap;
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo,
        GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::core::PCWSTR;

    // Map Win32 GDI device name (`\\.\DISPLAY1`) -> friendly EDID monitor model (`MAS1-272K611`).
    let mut friendly_by_gdi: HashMap<String, String> = HashMap::new();
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut num_paths, &mut num_modes) } == ERROR_SUCCESS {
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
        if unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &mut num_paths,
                paths.as_mut_ptr(),
                &mut num_modes,
                modes.as_mut_ptr(),
                None,
            )
        } == ERROR_SUCCESS
        {
            for path in paths.iter().take(num_paths as usize) {
                let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                        adapterId: path.sourceInfo.adapterId,
                        id: path.sourceInfo.id,
                    },
                    ..Default::default()
                };
                let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME {
                    header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                        r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                        size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                        adapterId: path.targetInfo.adapterId,
                        id: path.targetInfo.id,
                    },
                    ..Default::default()
                };
                if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } == 0
                    && unsafe { DisplayConfigGetDeviceInfo(&mut tgt.header) } == 0
                {
                    let gdi_end = src.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(src.viewGdiDeviceName.len());
                    let gdi = String::from_utf16_lossy(&src.viewGdiDeviceName[..gdi_end]);
                    let name_end = tgt.monitorFriendlyDeviceName.iter().position(|&c| c == 0).unwrap_or(tgt.monitorFriendlyDeviceName.len());
                    let model = String::from_utf16_lossy(&tgt.monitorFriendlyDeviceName[..name_end]).trim().to_string();
                    if !gdi.is_empty() && !model.is_empty() {
                        friendly_by_gdi.insert(gdi.to_ascii_uppercase(), model);
                    }
                }
            }
        }
    }

    let mut out = Vec::new();
    for mon in crate::dock::monitors::displays() {
        let gdi = mon.name.clone();
        let friendly = friendly_by_gdi
            .get(&gdi.to_ascii_uppercase())
            .cloned()
            .unwrap_or_else(|| gdi.trim_start_matches(r"\\.\").to_string());
        let gdi_w = crate::wide::wide(&gdi);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let (w, h, hz) = if unsafe { EnumDisplaySettingsW(PCWSTR(gdi_w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm) }.as_bool() {
            (dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency)
        } else {
            (mon.info.rect.width().max(0) as u32, mon.info.rect.height().max(0) as u32, 60)
        };
        out.push(DisplaySpec {
            name: friendly,
            width: w,
            height: h,
            refresh_hz: hz,
            primary: mon.primary,
        });
    }
    out.sort_by_key(|d| !d.primary);
    out
}

fn query_disks() -> Vec<DiskSpec> {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW};
    use windows::core::PCWSTR;
    const DRIVE_FIXED: u32 = 3;
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if (mask & (1 << i)) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        let root = format!("{letter}:\\");
        let root_w = crate::wide::wide(&root);
        if unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) } != DRIVE_FIXED {
            continue;
        }
        let mut free_avail = 0u64;
        let mut total = 0u64;
        let mut total_free = 0u64;
        if unsafe { GetDiskFreeSpaceExW(PCWSTR(root_w.as_ptr()), Some(&mut free_avail), Some(&mut total), Some(&mut total_free)) }.is_err() || total == 0 {
            continue;
        }
        let mut lbl_buf = [0u16; 128];
        let mut fs_buf = [0u16; 64];
        let _ = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_w.as_ptr()),
                Some(&mut lbl_buf),
                None,
                None,
                None,
                Some(&mut fs_buf),
            )
        };
        let label = {
            let end = lbl_buf.iter().position(|&c| c == 0).unwrap_or(lbl_buf.len());
            String::from_utf16_lossy(&lbl_buf[..end]).trim().to_string()
        };
        let filesystem = {
            let end = fs_buf.iter().position(|&c| c == 0).unwrap_or(fs_buf.len());
            String::from_utf16_lossy(&fs_buf[..end]).trim().to_string()
        };
        let used = total.saturating_sub(total_free);
        let pct = ((used as f64 / total as f64) * 100.0).round().clamp(0.0, 100.0) as u8;
        out.push(DiskSpec {
            letter,
            label,
            filesystem: if filesystem.is_empty() { "NTFS".into() } else { filesystem },
            used_bytes: used,
            total_bytes: total,
            used_pct: pct,
        });
    }
    out
}

fn query_local_ip() -> String {
    let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else { return String::new() };
    if sock.connect("1.1.1.1:80").is_err() {
        return String::new();
    }
    sock.local_addr().map(|a| a.ip().to_string()).unwrap_or_default()
}

fn query_locale() -> String {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if n > 1 {
        String::from_utf16_lossy(&buf[..(n as usize - 1)])
    } else {
        String::new()
    }
}

/// Reads full fastfetch-grade OS, CPU, GPU, RAM, Swap, Displays, Disks, Theme, IP, and Locale info
/// (blocking Win32/registry — always call off the UI thread).
pub fn read_system_about() -> SystemAbout {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::System::SystemInformation::{GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "ARM64",
        other => other,
    };

    let mut out = SystemAbout {
        arch: arch.to_string(),
        computer_name: std::env::var("COMPUTERNAME").unwrap_or_default(),
        user_name: std::env::var("USERNAME").unwrap_or_default(),
        uptime_secs: unsafe { GetTickCount64() } / 1000,
        cpu_threads: std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(0),
        shell_active: !crate::shell_switch::explorer_is_shell(),
        font_name: "Segoe UI".into(),
        local_ip: query_local_ip(),
        locale: query_locale(),
        displays: query_displays(),
        disks: query_disks(),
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

    if let Ok(k) = windows_registry::LOCAL_MACHINE.open(r"HARDWARE\DESCRIPTION\System\BIOS") {
        let board = k.get_string("BaseBoardProduct").unwrap_or_default().trim().to_string();
        let prod = k.get_string("SystemProductName").unwrap_or_default().trim().to_string();
        let valid = |s: &str| !s.is_empty() && !s.eq_ignore_ascii_case("To Be Filled By O.E.M.") && !s.eq_ignore_ascii_case("System Product Name");
        out.host_board = if valid(&board) {
            board
        } else if valid(&prod) {
            prod
        } else {
            k.get_string("BaseBoardManufacturer").unwrap_or_default().trim().to_string()
        };
    }

    if let Ok(k) = windows_registry::LOCAL_MACHINE.open(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") {
        out.cpu = k.get_string("ProcessorNameString").unwrap_or_default().trim().to_string();
        out.cpu_mhz = k.get_u32("~MHz").unwrap_or(0);
    }

    if let Ok(k) = windows_registry::CURRENT_USER.open(r"Control Panel\Cursors") {
        let scheme = k.get_string("").unwrap_or_default().trim().to_string();
        if !scheme.is_empty() {
            out.cursor_name = scheme;
        }
    }

    let accent = crate::accent::color();
    let mode = if crate::accent::system_is_dark() { "Dark" } else { "Light" };
    out.wm_theme = format!("DWM · #{:06X} ({mode})", accent & 0x00FF_FFFF);

    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    if unsafe { GlobalMemoryStatusEx(&mut ms) }.is_ok() {
        out.total_ram_bytes = ms.ullTotalPhys;
        out.used_ram_bytes = ms.ullTotalPhys.saturating_sub(ms.ullAvailPhys);
        out.ram_used_pct = ms.dwMemoryLoad.min(100) as u8;
        let page_total = ms.ullTotalPageFile.saturating_sub(ms.ullTotalPhys);
        let commit_used = ms.ullTotalPageFile.saturating_sub(ms.ullAvailPageFile);
        out.swap_total_bytes = page_total;
        out.swap_used_bytes = commit_used.saturating_sub(out.used_ram_bytes).min(page_total);
    }

    if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
        let mut best: Option<(String, u64)> = None;
        for i in 0..8 {
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            if let Ok(desc) = unsafe { adapter.GetDesc1() } {
                let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
                let vram = desc.DedicatedVideoMemory as u64;
                if !name.is_empty() && !name.contains("Microsoft Basic Render") {
                    if best.as_ref().is_none_or(|(_, bv)| vram > *bv) {
                        best = Some((name, vram));
                    }
                }
            }
        }
        if let Some((name, vram)) = best {
            out.gpu = name;
            out.gpu_vram_bytes = vram;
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
        assert_eq!(format_bytes_iec(32 * 1024 * 1024 * 1024), "32.00 GiB");
        let a = SystemAbout {
            os_name: "Windows 11 Pro".into(),
            display_version: "26H2".into(),
            build_full: "26300.10253".into(),
            arch: "x86_64".into(),
            host_board: "B660M Pro RS".into(),
            computer_name: "PC".into(),
            user_name: "User".into(),
            cpu: "Core i5".into(),
            cpu_threads: 20,
            cpu_mhz: 5300,
            gpu: "RX 9060 XT".into(),
            gpu_vram_bytes: 16 * 1024 * 1024 * 1024,
            total_ram_bytes: 32 * 1024 * 1024 * 1024,
            used_ram_bytes: 12 * 1024 * 1024 * 1024,
            ram_used_pct: 38,
            uptime_secs: 3600,
            shell_active: true,
            ..Default::default()
        };
        let s = format_about_summary(&a, "1.3.5");
        assert!(s.contains("User@PC"));
        assert!(s.contains("Windows 11 Pro 26H2 x86_64"));
        assert!(s.contains("WIN32_NT 10.0.26300.10253"));
        assert!(s.contains("B660M Pro RS"));
        assert!(s.contains("Shell Mode"));
    }
}
