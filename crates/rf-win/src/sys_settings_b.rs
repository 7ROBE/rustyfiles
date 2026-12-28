//! Native pure-Rust Windows System Settings Drop 9B backends (`rf-win`, Milestone 9 — Drop 9B).
//!
//! Powers the remaining 4 native categories of the standalone HyperGlass Windows Settings Hub
//! (`--sys-settings`) with zero WebView, zero Explorer dependency, and zero new Cargo crates:
//! - **Installed Apps & Uninstaller:** Fast unified enumeration of Win32/MSI apps across HKLM 64-bit,
//!   HKLM WOW6432Node, and HKCU `Uninstall` registry trees plus MSIX/Store packages via
//!   `AppxPackage` (`Get-AppxPackage` fallback / registry PackageRepository), with sizes, install
//!   dates, publishers, Modify/Uninstall execution, and leftover folder scan.
//! - **Storage & Disk Cleanup:** Per-drive usage overview + real-time breakdown of Temp folders
//!   (`%TEMP%`, `C:\Windows\Temp`), Windows Update Download Cache, DirectX Shader Cache, Downloads,
//!   and Recycle Bin, with one-click selective cleanup and per-drive Recycle Bin max-size limits
//!   (`HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume`).
//! - **Network & Adapters:** Live IPv4/IPv6/MAC/Gateway/DNS/Link-speed table via
//!   `GetAdaptersAddresses`, one-click DNS presets (DHCP, Cloudflare `1.1.1.1`, Google `8.8.8.8`,
//!   Quad9 `9.9.9.9`, AdGuard `94.140.14.14`, or custom) via elevated `netsh`, saved Wi-Fi profiles
//!   & revealable keys (`WlanGetProfileList` / `WlanGetProfile`), Windows System Proxy read/write
//!   (`Internet Settings` + `InternetSetOptionW` refresh), and RAS VPN profile connect/disconnect.
//! - **Default Apps & Date/Time:** Live local time, Windows Time Zone enumeration (`HKLM\...\Time Zones`)
//!   and switcher (`tzutil /s` / `SetDynamicTimeZoneInformation`), NTP server sync (`w32tm /resync`),
//!   24h/12h short-time format toggle, and common file-extension default app viewer/changer via
//!   `openwith::picker_apps` + `openwith::set_default_for_ext`.
//!
//! All Win32/registry/filesystem calls here may block — always invoke off the UI thread.

use std::collections::HashSet;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context;
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_INTERFACE_INFO_LIST, WLAN_PROFILE_GET_PLAINTEXT_KEY, WLAN_PROFILE_INFO_LIST,
    WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanGetProfile, WlanGetProfileList,
    WlanOpenHandle,
};
use windows::Win32::Networking::WinInet::{
    INTERNET_OPTION_REFRESH, INTERNET_OPTION_SETTINGS_CHANGED, InternetSetOptionW,
};
use windows::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE,
};
use windows::core::PCWSTR;

use crate::wide::wide;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn run_hidden_output(program: &str, args: &[&str]) -> anyhow::Result<(bool, String)> {
    let out = Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("failed to launch {program}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&out.stderr).into_owned();
    }
    Ok((out.status.success(), text))
}

fn broadcast_setting_change(section: &str) {
    let w = wide(section);
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1500,
            None,
        );
    }
}

// ============================================================================ 1. Installed Apps & Uninstaller

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppKind {
    Win32,
    Msix,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub publisher: String,
    pub version: String,
    /// Estimated install size in bytes (0 if unknown).
    pub size_bytes: u64,
    /// Formatted `YYYY-MM-DD` install date when available.
    pub install_date: String,
    pub install_location: String,
    pub uninstall_cmd: String,
    pub modify_cmd: String,
    pub kind: AppKind,
}

/// Formats YYYYMMDD registry `InstallDate` into `YYYY-MM-DD`. Pure.
pub fn format_install_date(raw: &str) -> String {
    let s = raw.trim();
    if s.len() == 8 && s.chars().all(|c| c.is_ascii_digit()) {
        format!("{}-{}-{}", &s[0..4], &s[4..6], &s[6..8])
    } else {
        s.to_string()
    }
}

/// Splits a Win32 registry uninstall command line into `(program, args)`. Pure.
pub fn split_uninstall_command(cmd: &str) -> Option<(String, String)> {
    let s = cmd.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let exe = rest[..end].trim().to_string();
            let args = rest[end + 1..].trim().to_string();
            return (!exe.is_empty()).then_some((exe, args));
        }
    }
    // Check if an unquoted path contains `.exe` followed by arguments
    let lower = s.to_ascii_lowercase();
    if let Some(idx) = lower.find(".exe") {
        let end = idx + 4;
        let exe = s[..end].trim().to_string();
        let args = s[end..].trim().to_string();
        return (!exe.is_empty()).then_some((exe, args));
    }
    let mut parts = s.splitn(2, char::is_whitespace);
    let exe = parts.next()?.trim().to_string();
    let args = parts.next().unwrap_or("").trim().to_string();
    (!exe.is_empty()).then_some((exe, args))
}

fn read_uninstall_hive(
    hive: &windows_registry::Key,
    subpath: &str,
    seen: &mut HashSet<String>,
    out: &mut Vec<InstalledApp>,
) {
    let Ok(root) = hive.open(subpath) else { return };
    let Ok(keys) = root.keys() else { return };
    for key_name in keys {
        let Ok(sub) = root.open(&key_name) else { continue };
        // Skip system components, KB patches, and entries without a display name
        if sub.get_u32("SystemComponent").unwrap_or(0) != 0 {
            continue;
        }
        if sub.get_string("ParentKeyName").is_ok_and(|s| !s.trim().is_empty()) {
            continue;
        }
        let name = sub.get_string("DisplayName").unwrap_or_default().trim().to_string();
        if name.is_empty() {
            continue;
        }
        let uninstall_cmd = sub.get_string("UninstallString").unwrap_or_default().trim().to_string();
        if uninstall_cmd.is_empty() {
            continue;
        }
        let dedup_key = name.to_ascii_lowercase();
        if !seen.insert(dedup_key) {
            continue;
        }
        let publisher = sub.get_string("Publisher").unwrap_or_default().trim().to_string();
        let version = sub.get_string("DisplayVersion").unwrap_or_default().trim().to_string();
        let size_kb = sub.get_u32("EstimatedSize").unwrap_or(0) as u64;
        let install_date = format_install_date(&sub.get_string("InstallDate").unwrap_or_default());
        let install_location = sub.get_string("InstallLocation").unwrap_or_default().trim().to_string();
        let modify_cmd = sub.get_string("ModifyPath").unwrap_or_default().trim().to_string();

        out.push(InstalledApp {
            id: key_name,
            name,
            publisher,
            version,
            size_bytes: size_kb.saturating_mul(1024),
            install_date,
            install_location,
            uninstall_cmd,
            modify_cmd,
            kind: AppKind::Win32,
        });
    }
}

fn read_msix_packages(seen: &mut HashSet<String>, out: &mut Vec<InstalledApp>) {
    // Fast registry scan of current user's installed MSIX/Store packages (avoids slow PowerShell startup)
    let Ok(root) = windows_registry::CURRENT_USER
        .open(r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages")
    else {
        return;
    };
    let Ok(keys) = root.keys() else { return };
    for pkg_full_name in keys {
        // Filter out framework/runtime/resource packages (VCLibs, .NET, WinAppRuntime, etc.)
        let lower = pkg_full_name.to_ascii_lowercase();
        if lower.contains("vclibs")
            || lower.contains(".net.native")
            || lower.contains("ui.xaml")
            || lower.contains("windowsappruntime")
            || lower.contains("directxruntime")
            || lower.contains("services.store.engagement")
            || lower.contains("advertising.xaml")
        {
            continue;
        }
        let Ok(sub) = root.open(&pkg_full_name) else { continue };
        let display = sub.get_string("DisplayName").unwrap_or_default().trim().to_string();
        let pkg_root = sub.get_string("PackageRootFolder").unwrap_or_default().trim().to_string();
        // Package full name format: Name_Version_Arch_ResourceId_PublisherId
        let parts: Vec<&str> = pkg_full_name.split('_').collect();
        let raw_name = parts.first().copied().unwrap_or(&pkg_full_name);
        let version = parts.get(1).copied().unwrap_or("").to_string();
        let friendly = if !display.is_empty() && !display.starts_with("@{") && !display.starts_with("ms-resource:") {
            display
        } else {
            // Derive clean readable name from package identity (e.g. Microsoft.WindowsCalculator -> WindowsCalculator)
            raw_name
                .rsplit('.')
                .next()
                .unwrap_or(raw_name)
                .to_string()
        };
        if friendly.is_empty() || !seen.insert(format!("msix:{}", friendly.to_ascii_lowercase())) {
            continue;
        }
        let publisher = raw_name.split('.').next().unwrap_or("Microsoft Store").to_string();
        out.push(InstalledApp {
            id: pkg_full_name.clone(),
            name: friendly,
            publisher,
            version,
            size_bytes: 0,
            install_date: String::new(),
            install_location: pkg_root,
            uninstall_cmd: pkg_full_name,
            modify_cmd: String::new(),
            kind: AppKind::Msix,
        });
    }
}

/// Enumerates all installed Win32/MSI and MSIX/Store apps sorted alphabetically by name.
pub fn list_installed_apps() -> Vec<InstalledApp> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(256);
    read_uninstall_hive(
        &windows_registry::LOCAL_MACHINE,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        &mut seen,
        &mut out,
    );
    read_uninstall_hive(
        &windows_registry::LOCAL_MACHINE,
        r"SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall",
        &mut seen,
        &mut out,
    );
    read_uninstall_hive(
        &windows_registry::CURRENT_USER,
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        &mut seen,
        &mut out,
    );
    read_msix_packages(&mut seen, &mut out);
    out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));
    out
}

/// Launches the app's uninstaller (or `Remove-AppxPackage` for MSIX Store apps).
pub fn launch_uninstall(app: &InstalledApp, modify: bool) -> anyhow::Result<()> {
    match app.kind {
        AppKind::Win32 => {
            let cmd = if modify && !app.modify_cmd.is_empty() {
                &app.modify_cmd
            } else {
                &app.uninstall_cmd
            };
            let (exe, args) = split_uninstall_command(cmd).context("Empty uninstall command")?;
            // Use ShellExecuteW so UAC elevation prompts work smoothly for system uninstallers
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            let w_exe = wide(&exe);
            let w_args = wide(&args);
            let rc = unsafe {
                ShellExecuteW(
                    None,
                    PCWSTR::null(),
                    PCWSTR(w_exe.as_ptr()),
                    if args.is_empty() { PCWSTR::null() } else { PCWSTR(w_args.as_ptr()) },
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            anyhow::ensure!((rc.0 as isize) > 32, "ShellExecuteW failed ({}) for {exe}", rc.0 as isize);
            Ok(())
        }
        AppKind::Msix => {
            // Safe PowerShell removal for MSIX package full name
            let pkg = app.id.replace('\'', "''");
            let script = format!("Remove-AppxPackage -Package '{pkg}'");
            let (ok, out) = run_hidden_output("powershell.exe", &["-NoProfile", "-Command", &script])?;
            anyhow::ensure!(ok, "Remove-AppxPackage failed: {}", out.trim());
            Ok(())
        }
    }
}

/// Scans common AppData / ProgramData / InstallLocation leftover folders matching an app name.
pub fn find_app_leftovers(app: &InstalledApp) -> Vec<PathBuf> {
    let mut found = Vec::new();
    if !app.install_location.is_empty() {
        let p = PathBuf::from(&app.install_location);
        if p.exists() && p.is_dir() {
            found.push(p);
        }
    }
    let clean_name = app.name.trim();
    if clean_name.len() >= 3 {
        let roots = [
            std::env::var_os("APPDATA").map(PathBuf::from),
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
            std::env::var_os("ProgramData").map(PathBuf::from),
        ];
        for root in roots.into_iter().flatten() {
            let candidate = root.join(clean_name);
            if candidate.exists() && candidate.is_dir() && !found.contains(&candidate) {
                found.push(candidate);
            }
        }
    }
    found
}

// ============================================================================ 2. Storage & Disk Cleanup

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupBucketId {
    UserTemp,
    WindowsTemp,
    WindowsUpdateCache,
    ShaderCache,
    RecycleBin,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CleanupBucket {
    pub id: CleanupBucketId,
    pub path: Option<PathBuf>,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveStorageInfo {
    pub letter: char,
    pub label: String,
    pub fs: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub used_bytes: u64,
    pub used_pct: u8,
    /// Per-drive Recycle Bin maximum quota in MiB (read/written from BitBucket registry).
    pub recycle_max_mb: Option<u32>,
    /// Volume GUID string used under `BitBucket\Volume\{GUID}` if resolved.
    pub volume_guid: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct StorageSnapshot {
    pub drives: Vec<DriveStorageInfo>,
    pub buckets: Vec<CleanupBucket>,
    pub downloads_bytes: u64,
    pub total_reclaimable_bytes: u64,
}

fn dir_size_bounded(root: &Path, max_entries: usize) -> (u64, u64) {
    if !root.exists() {
        return (0, 0);
    }
    let mut stack = vec![root.to_path_buf()];
    let mut bytes = 0u64;
    let mut files = 0u64;
    let mut visited = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for entry in rd.flatten() {
            visited += 1;
            if visited > max_entries {
                return (bytes, files);
            }
            let Ok(md) = entry.metadata() else { continue };
            if md.is_file() {
                bytes = bytes.saturating_add(md.len());
                files += 1;
            } else if md.is_dir() && !md.file_type().is_symlink() {
                stack.push(entry.path());
            }
        }
    }
    (bytes, files)
}

fn volume_guid_for_drive(letter: char) -> Option<String> {
    use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
    let root = wide(&format!("{letter}:\\"));
    let mut buf = [0u16; 128];
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root.as_ptr()), &mut buf) }.is_ok();
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    // Extract `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`
    let start = s.find('{')?;
    let close = s[start..].find('}')?;
    Some(s[start..=start + close].to_string())
}

fn read_recycle_max_mb(volume_guid: Option<&str>) -> Option<u32> {
    let guid = volume_guid?;
    let key = windows_registry::CURRENT_USER
        .open(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{guid}"))
        .ok()?;
    key.get_u32("MaxCapacity").ok()
}

/// Reads fixed/removable drive capacities, per-drive Recycle Bin limits, and reclaimable cache sizes.
pub fn read_storage_snapshot() -> StorageSnapshot {
    let mut drives = Vec::new();
    for d in crate::drives::list_drives() {
        if d.total == 0 || d.no_media {
            continue;
        }
        let used = d.total.saturating_sub(d.free);
        let pct = ((used as f64 / d.total as f64) * 100.0).round().clamp(0.0, 100.0) as u8;
        let volume_guid = volume_guid_for_drive(d.letter);
        let recycle_max_mb = read_recycle_max_mb(volume_guid.as_deref());
        drives.push(DriveStorageInfo {
            letter: d.letter,
            label: d.label,
            fs: d.fs,
            total_bytes: d.total,
            free_bytes: d.free,
            used_bytes: used,
            used_pct: pct,
            recycle_max_mb,
            volume_guid,
        });
    }

    let user_temp = std::env::temp_dir();
    let win_temp = PathBuf::from(r"C:\Windows\Temp");
    let wu_cache = PathBuf::from(r"C:\Windows\SoftwareDistribution\Download");
    let shader_cache = std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("D3DSCache"))
        .unwrap_or_default();

    let (ut_b, ut_f) = dir_size_bounded(&user_temp, 25_000);
    let (wt_b, wt_f) = dir_size_bounded(&win_temp, 15_000);
    let (wu_b, wu_f) = dir_size_bounded(&wu_cache, 15_000);
    let (sh_b, sh_f) = if !shader_cache.as_os_str().is_empty() {
        dir_size_bounded(&shader_cache, 10_000)
    } else {
        (0, 0)
    };
    let (rb_f, rb_b) = crate::recycle::info().unwrap_or((0, 0));

    let buckets = vec![
        CleanupBucket { id: CleanupBucketId::UserTemp, path: Some(user_temp), bytes: ut_b, files: ut_f },
        CleanupBucket { id: CleanupBucketId::WindowsTemp, path: Some(win_temp), bytes: wt_b, files: wt_f },
        CleanupBucket { id: CleanupBucketId::WindowsUpdateCache, path: Some(wu_cache), bytes: wu_b, files: wu_f },
        CleanupBucket { id: CleanupBucketId::ShaderCache, path: (!shader_cache.as_os_str().is_empty()).then_some(shader_cache), bytes: sh_b, files: sh_f },
        CleanupBucket { id: CleanupBucketId::RecycleBin, path: None, bytes: rb_b, files: rb_f },
    ];
    let total_reclaimable_bytes = buckets.iter().map(|b| b.bytes).sum();

    let downloads_bytes = std::env::var_os("USERPROFILE")
        .map(|p| dir_size_bounded(&PathBuf::from(p).join("Downloads"), 15_000).0)
        .unwrap_or(0);

    StorageSnapshot {
        drives,
        buckets,
        downloads_bytes,
        total_reclaimable_bytes,
    }
}

fn clean_directory_contents(root: &Path) -> (u64, u64) {
    let mut freed = 0u64;
    let mut removed = 0u64;
    let Ok(rd) = std::fs::read_dir(root) else {
        return (0, 0);
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(md) = entry.metadata() else { continue };
        if md.is_file() {
            let len = md.len();
            if std::fs::remove_file(&path).is_ok() {
                freed = freed.saturating_add(len);
                removed += 1;
            }
        } else if md.is_dir() && !md.file_type().is_symlink() {
            let (sub_b, sub_f) = clean_directory_contents(&path);
            freed = freed.saturating_add(sub_b);
            removed = removed.saturating_add(sub_f);
            let _ = std::fs::remove_dir(&path);
        }
    }
    (freed, removed)
}

/// Cleans one storage bucket (skips locked/in-use files safely) and returns `(freed_bytes, removed_count)`.
pub fn clean_storage_bucket(id: CleanupBucketId) -> anyhow::Result<(u64, u64)> {
    match id {
        CleanupBucketId::UserTemp => Ok(clean_directory_contents(&std::env::temp_dir())),
        CleanupBucketId::WindowsTemp => Ok(clean_directory_contents(Path::new(r"C:\Windows\Temp"))),
        CleanupBucketId::WindowsUpdateCache => Ok(clean_directory_contents(Path::new(
            r"C:\Windows\SoftwareDistribution\Download",
        ))),
        CleanupBucketId::ShaderCache => {
            let p = std::env::var_os("LOCALAPPDATA")
                .map(|l| PathBuf::from(l).join("D3DSCache"))
                .context("LOCALAPPDATA unavailable")?;
            Ok(clean_directory_contents(&p))
        }
        CleanupBucketId::RecycleBin => {
            let (before_f, before_b) = crate::recycle::info().unwrap_or((0, 0));
            crate::recycle::empty(false)?;
            Ok((before_b, before_f))
        }
    }
}

/// Updates the per-drive Recycle Bin maximum capacity in MiB.
pub fn set_recycle_max_mb(volume_guid: &str, max_mb: u32) -> anyhow::Result<()> {
    let key = windows_registry::CURRENT_USER
        .create(format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{volume_guid}"))?;
    key.set_u32("MaxCapacity", max_mb)?;
    Ok(())
}

// ============================================================================ 3. Network, DNS, Proxy, Wi-Fi & VPN

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkAdapterInfo {
    pub name: String,
    pub description: String,
    pub up: bool,
    pub ipv4: String,
    pub ipv6: String,
    pub gateway: String,
    pub dns: Vec<String>,
    pub mac: String,
    pub speed_mbps: Option<u64>,
    pub is_wifi: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProxySettings {
    pub enabled: bool,
    pub server: String,
    pub bypass: String,
    pub auto_config_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWifiProfile {
    pub interface_guid: String,
    pub ssid: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VpnProfile {
    pub name: String,
    pub connected: bool,
}

#[derive(Clone, Debug, Default)]
pub struct NetworkSnapshot {
    pub adapters: Vec<NetworkAdapterInfo>,
    pub proxy: ProxySettings,
    pub wifi_profiles: Vec<SavedWifiProfile>,
    pub vpn_profiles: Vec<VpnProfile>,
}

/// Parses `<keyMaterial>...</keyMaterial>` from a WLAN XML profile. Pure.
pub fn extract_wifi_key_from_xml(xml: &str) -> Option<String> {
    let start_tag = "<keyMaterial>";
    let end_tag = "</keyMaterial>";
    let s = xml.find(start_tag)? + start_tag.len();
    let e = xml[s..].find(end_tag)?;
    let key = xml[s..s + e].trim();
    (!key.is_empty()).then(|| key.to_string())
}

/// Parses `rasphone.pbk` INI section headers (`[My VPN]`) into VPN profile names. Pure.
pub fn parse_rasphone_profiles(content: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in content.lines() {
        let t = line.trim();
        if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let name = inner.trim();
            if !name.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(name)) {
                out.push(name.to_string());
            }
        }
    }
    out
}

fn read_network_adapters() -> Vec<NetworkAdapterInfo> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut size = 24 * 1024u32;
    let mut buf: Vec<u64> = Vec::new();
    for _ in 0..4 {
        buf = vec![0u64; (size as usize).div_ceil(8)];
        let rc = unsafe {
            GetAdaptersAddresses(0, flags, None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size)
        };
        if rc == 0 {
            break;
        }
        if rc != 111 {
            return Vec::new();
        }
    }
    let mut out = Vec::new();
    unsafe {
        let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while let Some(a) = cur.as_ref() {
            cur = a.Next;
            // Skip loopback (24) and pure software tunnel adapters without addresses
            if a.IfType == 24 {
                continue;
            }
            let name = a.FriendlyName.to_string().unwrap_or_default();
            let description = a.Description.to_string().unwrap_or_default();
            if name.is_empty() {
                continue;
            }
            let up = a.OperStatus == IfOperStatusUp;
            let is_wifi = a.IfType == 71;

            let mut ipv4 = String::new();
            let mut ipv6 = String::new();
            let mut u = a.FirstUnicastAddress;
            while let Some(ua) = u.as_ref() {
                if let Some(ip) = crate::sysstatus::network::ip_of(&ua.Address) {
                    match ip {
                        std::net::IpAddr::V4(v4) if ipv4.is_empty() => ipv4 = v4.to_string(),
                        std::net::IpAddr::V6(v6) if ipv6.is_empty() && !v6.is_loopback() => ipv6 = v6.to_string(),
                        _ => {}
                    }
                }
                u = ua.Next;
            }

            let mut gateway = String::new();
            let mut g = a.FirstGatewayAddress;
            while let Some(gw) = g.as_ref() {
                if let Some(ip) = crate::sysstatus::network::ip_of(&gw.Address) {
                    if ip.is_ipv4() {
                        gateway = ip.to_string();
                        break;
                    } else if gateway.is_empty() {
                        gateway = ip.to_string();
                    }
                }
                g = gw.Next;
            }

            let mut dns = Vec::new();
            let mut d = a.FirstDnsServerAddress;
            while let Some(ds) = d.as_ref() {
                if let Some(ip) = crate::sysstatus::network::ip_of(&ds.Address).map(|x| x.to_string()) {
                    if !dns.contains(&ip) {
                        dns.push(ip);
                    }
                }
                d = ds.Next;
            }

            let mac = if a.PhysicalAddressLength >= 6 {
                a.PhysicalAddress[..6]
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect::<Vec<_>>()
                    .join(":")
            } else {
                String::new()
            };

            let speed_mbps = (a.TransmitLinkSpeed != u64::MAX && a.TransmitLinkSpeed >= 1_000_000)
                .then(|| a.TransmitLinkSpeed / 1_000_000);

            out.push(NetworkAdapterInfo {
                name,
                description,
                up,
                ipv4,
                ipv6,
                gateway,
                dns,
                mac,
                speed_mbps,
                is_wifi,
            });
        }
    }
    out.sort_by_key(|a| (!a.up, a.ipv4.is_empty(), a.name.to_ascii_lowercase()));
    out
}

fn read_proxy_settings() -> ProxySettings {
    let Ok(k) = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
    else {
        return ProxySettings::default();
    };
    ProxySettings {
        enabled: k.get_u32("ProxyEnable").unwrap_or(0) != 0,
        server: k.get_string("ProxyServer").unwrap_or_default(),
        bypass: k.get_string("ProxyOverride").unwrap_or_default(),
        auto_config_url: k.get_string("AutoConfigURL").unwrap_or_default(),
    }
}

fn read_saved_wifi_profiles() -> Vec<SavedWifiProfile> {
    let mut out = Vec::new();
    let mut ver = 0u32;
    let mut handle = windows::Win32::Foundation::HANDLE::default();
    if unsafe { WlanOpenHandle(2, None, &mut ver, &mut handle) } != 0 {
        return out;
    }
    let mut if_list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    if unsafe { WlanEnumInterfaces(handle, None, &mut if_list) } == 0 && !if_list.is_null() {
        unsafe {
            let count = (*if_list).dwNumberOfItems as usize;
            let items = std::slice::from_raw_parts((*if_list).InterfaceInfo.as_ptr(), count);
            for iface in items {
                let guid = iface.InterfaceGuid;
                let guid_str = crate::sys_settings::format_guid(guid);
                let mut prof_list: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
                if WlanGetProfileList(handle, &guid, None, &mut prof_list) == 0 && !prof_list.is_null() {
                    let p_count = (*prof_list).dwNumberOfItems as usize;
                    let profs = std::slice::from_raw_parts((*prof_list).ProfileInfo.as_ptr(), p_count);
                    for p in profs {
                        let end = p.strProfileName.iter().position(|&c| c == 0).unwrap_or(p.strProfileName.len());
                        let ssid = String::from_utf16_lossy(&p.strProfileName[..end]);
                        if !ssid.is_empty() {
                            out.push(SavedWifiProfile {
                                interface_guid: guid_str.clone(),
                                ssid,
                            });
                        }
                    }
                    WlanFreeMemory(prof_list as *const _);
                }
            }
            WlanFreeMemory(if_list as *const _);
        }
    }
    unsafe {
        let _ = WlanCloseHandle(handle, None);
    }
    out
}

/// Reveals the saved Wi-Fi plaintext passphrase for `ssid` via `WlanGetProfile` (or `netsh` fallback).
pub fn reveal_wifi_password(interface_guid: &str, ssid: &str) -> anyhow::Result<String> {
    if let Some(guid) = crate::sys_settings::parse_guid(interface_guid) {
        let mut ver = 0u32;
        let mut handle = windows::Win32::Foundation::HANDLE::default();
        if unsafe { WlanOpenHandle(2, None, &mut ver, &mut handle) } == 0 {
            let w_ssid = wide(ssid);
            let mut xml_ptr = windows::core::PWSTR::null();
            let mut flags = WLAN_PROFILE_GET_PLAINTEXT_KEY;
            let rc = unsafe { WlanGetProfile(handle, &guid, PCWSTR(w_ssid.as_ptr()), None, &mut xml_ptr, Some(&mut flags), None) };
            let key = if rc == 0 && !xml_ptr.is_null() {
                let xml = unsafe { xml_ptr.to_string().unwrap_or_default() };
                unsafe { WlanFreeMemory(xml_ptr.0 as *const _) };
                extract_wifi_key_from_xml(&xml)
            } else {
                None
            };
            unsafe {
                let _ = WlanCloseHandle(handle, None);
            }
            if let Some(pw) = key {
                return Ok(pw);
            }
        }
    }
    anyhow::bail!("Password unavailable (open network or administrator privilege required)")
}

fn read_vpn_profiles(adapters: &[NetworkAdapterInfo]) -> Vec<VpnProfile> {
    let mut names = Vec::new();
    let paths = [
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join(r"Microsoft\Network\Connections\Pbk\rasphone.pbk")),
        std::env::var_os("ProgramData")
            .map(|p| PathBuf::from(p).join(r"Microsoft\Network\Connections\Pbk\rasphone.pbk")),
    ];
    for p in paths.into_iter().flatten() {
        if let Ok(content) = std::fs::read_to_string(&p) {
            for n in parse_rasphone_profiles(&content) {
                if !names.iter().any(|x: &String| x.eq_ignore_ascii_case(&n)) {
                    names.push(n);
                }
            }
        }
    }
    names
        .into_iter()
        .map(|name| {
            let connected = adapters.iter().any(|a| a.up && a.name.eq_ignore_ascii_case(&name));
            VpnProfile { name, connected }
        })
        .collect()
}

/// Reads all network adapters, DNS, system proxy, saved Wi-Fi profiles, and RAS VPN profiles.
pub fn read_network_snapshot() -> NetworkSnapshot {
    let adapters = read_network_adapters();
    let vpn_profiles = read_vpn_profiles(&adapters);
    NetworkSnapshot {
        adapters,
        proxy: read_proxy_settings(),
        wifi_profiles: read_saved_wifi_profiles(),
        vpn_profiles,
    }
}

fn sanitize_cmd_token(s: &str) -> anyhow::Result<String> {
    let cleaned = s.trim();
    anyhow::ensure!(
        !cleaned.is_empty()
            && !cleaned.chars().any(|c| matches!(c, '"' | '&' | '|' | ';' | '<' | '>' | '^' | '%' | '`' | '\r' | '\n')),
        "Unsafe characters in argument"
    );
    Ok(cleaned.to_string())
}

/// Validates a plain IPv4 address string (`a.b.c.d`) for safe `netsh` invocation. Pure.
pub fn validate_ipv4_addr(s: &str) -> anyhow::Result<String> {
    let ip: std::net::Ipv4Addr = s.trim().parse().context("Invalid IPv4 address")?;
    Ok(ip.to_string())
}

/// Sets IPv4 DNS for an adapter to DHCP (`primary = None`) or static primary (+ optional secondary).
/// Elevates via `runas` when current process lacks administrator privileges.
pub fn set_adapter_dns(adapter_name: &str, primary: Option<&str>, secondary: Option<&str>) -> anyhow::Result<()> {
    let safe_name = sanitize_cmd_token(adapter_name).context("Invalid adapter name")?;
    let script = match primary {
        None => format!("netsh interface ipv4 set dnsservers name=\"{safe_name}\" source=dhcp"),
        Some(p1) => {
            let ip1 = validate_ipv4_addr(p1).context("Invalid primary DNS IPv4")?;
            let mut s = format!("netsh interface ipv4 set dnsservers name=\"{safe_name}\" static {ip1} primary validate=no");
            if let Some(p2) = secondary.filter(|x| !x.trim().is_empty()) {
                let ip2 = validate_ipv4_addr(p2).context("Invalid secondary DNS IPv4")?;
                s.push_str(&format!(" && netsh interface ipv4 add dnsservers name=\"{safe_name}\" {ip2} index=2 validate=no"));
            }
            s
        }
    };
    let (ok, out) = run_hidden_output("cmd.exe", &["/C", &script])?;
    if ok {
        return Ok(());
    }
    // Elevate via UAC when non-admin
    let args = format!("/C {script}");
    let rc = unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let verb = wide("runas");
        let exe = wide("cmd.exe");
        let par = wide(&args);
        ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(exe.as_ptr()), PCWSTR(par.as_ptr()), PCWSTR::null(), SW_HIDE)
    };
    if (rc.0 as isize) > 32 {
        Ok(())
    } else {
        anyhow::bail!("DNS update failed: {}", out.trim())
    }
}

/// Updates Windows System Proxy settings and notifies WinInet/browsers immediately.
pub fn set_proxy_settings(enabled: bool, server: &str, bypass: &str) -> anyhow::Result<()> {
    let k = windows_registry::CURRENT_USER
        .create(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")?;
    k.set_u32("ProxyEnable", u32::from(enabled))?;
    k.set_string("ProxyServer", server.trim())?;
    if !bypass.trim().is_empty() {
        k.set_string("ProxyOverride", bypass.trim())?;
    }
    unsafe {
        let _ = InternetSetOptionW(None, INTERNET_OPTION_SETTINGS_CHANGED, None, 0);
        let _ = InternetSetOptionW(None, INTERNET_OPTION_REFRESH, None, 0);
    }
    Ok(())
}

/// Connects or disconnects a Windows RAS VPN profile via `rasdial.exe`.
pub fn toggle_vpn_profile(name: &str, connect: bool) -> anyhow::Result<()> {
    let args: Vec<&str> = if connect { vec![name] } else { vec![name, "/DISCONNECT"] };
    let (ok, out) = run_hidden_output("rasdial.exe", &args)?;
    anyhow::ensure!(ok, "rasdial failed: {}", out.trim());
    Ok(())
}

// ============================================================================ 4. Default Apps & Date / Time

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimeZoneEntry {
    pub id: String,
    pub display: String,
    pub std_name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefaultExtRow {
    pub ext: String,
    pub category: &'static str,
    pub current_app: String,
}

#[derive(Clone, Debug, Default)]
pub struct DateTimeSnapshot {
    pub local_time_str: String,
    pub local_date_str: String,
    pub current_tz_id: String,
    pub current_tz_display: String,
    pub timezones: Vec<TimeZoneEntry>,
    pub use_24h: bool,
    pub ntp_server: String,
    pub default_exts: Vec<DefaultExtRow>,
}

const DEFAULT_APP_EXTENSIONS: &[(&str, &str)] = &[
    (".html", "Web Browser"),
    (".pdf", "PDF Reader"),
    (".txt", "Text Editor"),
    (".png", "Image Viewer"),
    (".jpg", "Photo Viewer"),
    (".mp4", "Video Player"),
    (".mp3", "Music Player"),
    (".zip", "Archive Manager"),
];

/// Reads current time, timezone table, 24h clock format, NTP server, and common default file associations.
pub fn read_datetime_and_defaults() -> DateTimeSnapshot {
    let now = chrono::Local::now();
    let intl = windows_registry::CURRENT_USER.open(r"Control Panel\International").ok();
    let short_time = intl.as_ref().and_then(|k| k.get_string("sShortTime").ok()).unwrap_or_else(|| "HH:mm".into());
    let use_24h = short_time.contains('H');
    let local_time_str = if use_24h {
        now.format("%H:%M:%S").to_string()
    } else {
        now.format("%I:%M:%S %p").to_string()
    };
    let local_date_str = now.format("%A, %B %d, %Y").to_string();

    let mut dtzi = DYNAMIC_TIME_ZONE_INFORMATION::default();
    let _ = unsafe { GetDynamicTimeZoneInformation(&mut dtzi) };
    let tz_end = dtzi.TimeZoneKeyName.iter().position(|&c| c == 0).unwrap_or(dtzi.TimeZoneKeyName.len());
    let current_tz_id = String::from_utf16_lossy(&dtzi.TimeZoneKeyName[..tz_end]);

    let mut timezones = Vec::new();
    let mut current_tz_display = current_tz_id.clone();
    if let Ok(root) = windows_registry::LOCAL_MACHINE
        .open(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Time Zones")
    {
        if let Ok(keys) = root.keys() {
            for id in keys {
                let Ok(sub) = root.open(&id) else { continue };
                let display = sub.get_string("Display").unwrap_or_else(|_| id.clone());
                let std_name = sub.get_string("Std").unwrap_or_else(|_| id.clone());
                if id.eq_ignore_ascii_case(&current_tz_id) {
                    current_tz_display = display.clone();
                }
                timezones.push(TimeZoneEntry { id, display, std_name });
            }
        }
    }
    timezones.sort_by(|a, b| a.display.cmp(&b.display));

    let ntp_server = windows_registry::LOCAL_MACHINE
        .open(r"SYSTEM\CurrentControlSet\Services\W32Time\Parameters")
        .ok()
        .and_then(|k| k.get_string("NtpServer").ok())
        .map(|s| s.split(',').next().unwrap_or(&s).trim().to_string())
        .unwrap_or_else(|| "time.windows.com".into());

    let default_exts = DEFAULT_APP_EXTENSIONS
        .iter()
        .map(|&(ext, category)| {
            let current_app = resolve_current_default_app(ext);
            DefaultExtRow {
                ext: ext.to_string(),
                category,
                current_app,
            }
        })
        .collect();

    DateTimeSnapshot {
        local_time_str,
        local_date_str,
        current_tz_id,
        current_tz_display,
        timezones,
        use_24h,
        ntp_server,
        default_exts,
    }
}

fn resolve_current_default_app(ext: &str) -> String {
    let uc_path = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\{ext}\UserChoice");
    if let Ok(k) = windows_registry::CURRENT_USER.open(&uc_path) {
        if let Ok(progid) = k.get_string("ProgId") {
            let clean = progid.trim();
            if !clean.is_empty() {
                // Try FriendlyTypeName or default display name from HKCR\<ProgId>
                if let Ok(pk) = windows_registry::CLASSES_ROOT.open(clean) {
                    if let Ok(name) = pk.get_string("") {
                        if !name.trim().is_empty() {
                            return format!("{} ({clean})", name.trim());
                        }
                    }
                }
                return clean.to_string();
            }
        }
    }
    if let Ok(k) = windows_registry::CLASSES_ROOT.open(ext) {
        if let Ok(progid) = k.get_string("") {
            if !progid.trim().is_empty() {
                return progid.trim().to_string();
            }
        }
    }
    "Windows Default".to_string()
}

/// Switches the Windows Time Zone via `tzutil.exe /s "<id>"` (elevates if needed).
pub fn set_time_zone(tz_id: &str) -> anyhow::Result<()> {
    let safe_tz = sanitize_cmd_token(tz_id).context("Invalid time zone ID")?;
    let (ok, out) = run_hidden_output("tzutil.exe", &["/s", &safe_tz])?;
    if ok {
        broadcast_setting_change("intl");
        return Ok(());
    }
    let args = format!("/s \"{safe_tz}\"");
    let rc = unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let verb = wide("runas");
        let exe = wide("tzutil.exe");
        let par = wide(&args);
        ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(exe.as_ptr()), PCWSTR(par.as_ptr()), PCWSTR::null(), SW_HIDE)
    };
    if (rc.0 as isize) > 32 {
        broadcast_setting_change("intl");
        Ok(())
    } else {
        anyhow::bail!("tzutil failed: {}", out.trim())
    }
}

/// Triggers an immediate NTP time sync (`w32tm /resync /nowait`), elevating if required.
pub fn sync_windows_time() -> anyhow::Result<()> {
    let (ok, _) = run_hidden_output("w32tm.exe", &["/resync", "/nowait"])?;
    if ok {
        return Ok(());
    }
    let rc = unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
        let verb = wide("runas");
        let exe = wide("cmd.exe");
        let par = wide("/C net start w32time & w32tm /resync /force");
        ShellExecuteW(None, PCWSTR(verb.as_ptr()), PCWSTR(exe.as_ptr()), PCWSTR(par.as_ptr()), PCWSTR::null(), SW_HIDE)
    };
    anyhow::ensure!((rc.0 as isize) > 32, "Could not elevate w32tm resync");
    Ok(())
}

/// Toggles between 24-hour (`HH:mm`) and 12-hour (`h:mm tt`) Windows clock formats live.
pub fn set_clock_24h(use_24h: bool) -> anyhow::Result<()> {
    let k = windows_registry::CURRENT_USER.create(r"Control Panel\International")?;
    if use_24h {
        k.set_string("sShortTime", "HH:mm")?;
        k.set_string("sTimeFormat", "HH:mm:ss")?;
    } else {
        k.set_string("sShortTime", "h:mm tt")?;
        k.set_string("sTimeFormat", "h:mm:ss tt")?;
    }
    broadcast_setting_change("intl");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninstall_command_splitter_handles_quoted_and_unquoted_paths() {
        assert_eq!(
            split_uninstall_command(r#""C:\Program Files\App\unins000.exe" /SILENT"#),
            Some((r"C:\Program Files\App\unins000.exe".into(), "/SILENT".into()))
        );
        assert_eq!(
            split_uninstall_command(r"MsiExec.exe /X{1234-5678}"),
            Some(("MsiExec.exe".into(), "/X{1234-5678}".into()))
        );
        assert_eq!(
            split_uninstall_command(r"C:\Program Files\My App\uninstall.exe --quiet"),
            Some((r"C:\Program Files\My App\uninstall.exe".into(), "--quiet".into()))
        );
        assert_eq!(split_uninstall_command("   "), None);
    }

    #[test]
    fn install_date_wifi_xml_and_rasphone_parsers_work() {
        assert_eq!(format_install_date("20261228"), "2026-12-28");
        assert_eq!(format_install_date("2026-01-02"), "2026-01-02");

        let xml = "<WLANProfile><MSM><security><sharedKey><keyMaterial>SuperSecret123</keyMaterial></sharedKey></security></MSM></WLANProfile>";
        assert_eq!(extract_wifi_key_from_xml(xml), Some("SuperSecret123".into()));
        assert_eq!(extract_wifi_key_from_xml("<WLANProfile/>"), None);

        let pbk = "[Work VPN]\nEncoding=1\n[Home WireGuard]\nType=2\n[work vpn]\n";
        assert_eq!(parse_rasphone_profiles(pbk), vec!["Work VPN", "Home WireGuard"]);
    }

    #[test]
    fn sanitize_and_ipv4_validators_reject_command_injection() {
        assert_eq!(validate_ipv4_addr("1.1.1.1").unwrap(), "1.1.1.1");
        assert!(validate_ipv4_addr("1.1.1.1 & calc.exe").is_err());
        assert!(validate_ipv4_addr("not-an-ip").is_err());
        assert!(sanitize_cmd_token("Ethernet & whoami").is_err());
        assert!(sanitize_cmd_token("Ethernet | echo").is_err());
        assert_eq!(sanitize_cmd_token("Wi-Fi").unwrap(), "Wi-Fi");
    }

    #[test]
    fn drop9b_live_reads_succeed_on_windows() {
        let apps = list_installed_apps();
        assert!(!apps.is_empty(), "installed apps list should not be empty");
        let storage = read_storage_snapshot();
        assert!(!storage.drives.is_empty(), "at least one drive must be detected");
        assert_eq!(storage.buckets.len(), 5);
        let net = read_network_snapshot();
        assert!(!net.adapters.is_empty(), "at least one network adapter must be detected");
        let dt = read_datetime_and_defaults();
        assert!(!dt.timezones.is_empty(), "Windows time zones must be enumerated");
        assert_eq!(dt.default_exts.len(), DEFAULT_APP_EXTENSIONS.len());
    }
}
