//! Native pure-Rust drive management helpers (`rf-win`, Milestone 8):
//! - **Format Drive:** inspects volume geometry, enforces strict OS/system-drive protection, builds
//!   validated `format.com` arguments, and executes formatting cleanly off the UI thread.
//! - **Map / Disconnect Network Drive:** enumerates free drive letters and active mapped SMB
//!   drives, maps shares via `WNetAddConnection2W` (with optional credentials & persistent
//!   reconnect), and disconnects via `WNetCancelConnection2W`.

use std::path::{Path, PathBuf};

/// Supported filesystems for the HyperGlass Format Drive dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatFs {
    Ntfs,
    ExFat,
    Fat32,
}

impl FormatFs {
    pub const ALL: [FormatFs; 3] = [FormatFs::Ntfs, FormatFs::ExFat, FormatFs::Fat32];

    pub fn cli_name(self) -> &'static str {
        match self {
            FormatFs::Ntfs => "NTFS",
            FormatFs::ExFat => "exFAT",
            FormatFs::Fat32 => "FAT32",
        }
    }

    pub fn max_label_len(self) -> usize {
        match self {
            FormatFs::Ntfs => 32,
            FormatFs::ExFat | FormatFs::Fat32 => 11,
        }
    }
}

/// Snapshot of a local or removable drive shown in the Format Drive dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VolumeInfo {
    pub letter: char,
    pub label: String,
    pub filesystem: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
    pub removable: bool,
    pub protected: bool,
}

/// Parameters submitted from the Format Drive dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatOptions {
    pub letter: char,
    pub fs: FormatFs,
    pub label: String,
    /// Optional allocation unit size in bytes (e.g. `Some(4096)`), or `None` for filesystem default.
    pub allocation_bytes: Option<u32>,
    pub quick: bool,
}

/// An active mapped network drive (`Z:` -> `\\server\share`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedDrive {
    pub letter: char,
    pub remote: String,
}

/// Returns the Windows system drive letter (e.g. `'C'`). Pure helper around env vars.
pub fn system_drive_letter() -> char {
    std::env::var("SystemDrive")
        .or_else(|_| std::env::var("SystemRoot"))
        .ok()
        .and_then(|s| s.chars().find(|c| c.is_ascii_alphabetic()))
        .map(|c| c.to_ascii_uppercase())
        .unwrap_or('C')
}

/// Pure safety guard: blocks formatting the OS/boot drive or any non-alphabetic drive letter.
pub fn is_protected_drive_letter(letter: char, sys_drive: char) -> bool {
    let up = letter.to_ascii_uppercase();
    !up.is_ascii_alphabetic() || up == sys_drive.to_ascii_uppercase() || up == 'C'
}

/// Strips characters illegal in Windows volume labels and truncates to the filesystem's limit. Pure.
pub fn sanitize_volume_label(raw: &str, fs: FormatFs) -> String {
    let illegal = |c: char| matches!(c, '*' | '?' | '/' | '\\' | '|' | '.' | ',' | ';' | ':' | '+' | '=' | '[' | ']' | '<' | '>' | '"' | '\t' | '\r' | '\n');
    raw.trim()
        .chars()
        .filter(|&c| !c.is_control() && !illegal(c))
        .take(fs.max_label_len())
        .collect()
}

/// Validates `opts` and builds the exact argument list for `format.com`. Pure.
pub fn build_format_args(opts: &FormatOptions, sys_drive: char) -> anyhow::Result<Vec<String>> {
    let letter = opts.letter.to_ascii_uppercase();
    if is_protected_drive_letter(letter, sys_drive) {
        anyhow::bail!("Refusing to format protected system drive {letter}:");
    }
    let mut args = vec![format!("{letter}:"), format!("/FS:{}", opts.fs.cli_name())];
    let label = sanitize_volume_label(&opts.label, opts.fs);
    args.push(format!("/V:{label}"));
    if let Some(a) = opts.allocation_bytes {
        let valid = matches!(a, 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768 | 65536 | 131072 | 262144 | 524288 | 1048576);
        if !valid {
            anyhow::bail!("Unsupported allocation unit size: {a}");
        }
        args.push(format!("/A:{a}"));
    }
    if opts.quick {
        args.push("/Q".into());
    }
    args.push("/Y".into());
    Ok(args)
}

/// Reads volume metadata for `letter` (blocking Win32 — call off the UI thread).
pub fn inspect_volume(letter: char) -> Option<VolumeInfo> {
    use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW};
    use windows::core::PCWSTR;

    let up = letter.to_ascii_uppercase();
    if !up.is_ascii_alphabetic() {
        return None;
    }
    let root = format!("{up}:\\");
    let root_w = crate::wide::wide(&root);
    let dtype = unsafe { GetDriveTypeW(PCWSTR(root_w.as_ptr())) };
    // DRIVE_NO_ROOT_DIR = 1, DRIVE_UNKNOWN = 0, DRIVE_CDROM = 5, DRIVE_REMOTE = 4
    if dtype <= 1 || dtype == 4 || dtype == 5 {
        return None;
    }
    let mut vol_name = [0u16; 261];
    let mut fs_name = [0u16; 64];
    let mut serial = 0u32;
    let mut max_comp = 0u32;
    let mut flags = 0u32;
    let ok = unsafe {
        GetVolumeInformationW(
            PCWSTR(root_w.as_ptr()),
            Some(&mut vol_name),
            Some(&mut serial),
            Some(&mut max_comp),
            Some(&mut flags),
            Some(&mut fs_name),
        )
    }
    .is_ok();
    let label = if ok {
        let end = vol_name.iter().position(|&c| c == 0).unwrap_or(vol_name.len());
        String::from_utf16_lossy(&vol_name[..end])
    } else {
        String::new()
    };
    let filesystem = if ok {
        let end = fs_name.iter().position(|&c| c == 0).unwrap_or(fs_name.len());
        String::from_utf16_lossy(&fs_name[..end])
    } else {
        String::new()
    };
    let mut free_avail = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(root_w.as_ptr()), Some(&mut free_avail), Some(&mut total), Some(&mut total_free)) };
    let sys = system_drive_letter();
    Some(VolumeInfo {
        letter: up,
        label,
        filesystem,
        total_bytes: total,
        free_bytes: total_free,
        removable: dtype == 2,
        protected: is_protected_drive_letter(up, sys),
    })
}

/// Formats `opts.letter` via elevated `format.com` (blocking — call off the UI thread).
/// Refuses protected system drives. Waits for completion and returns an error if UAC is cancelled
/// or `format.com` exits non-zero.
pub fn format_volume(opts: &FormatOptions) -> anyhow::Result<()> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let args = build_format_args(opts, system_drive_letter())?;
    let param_str = args
        .iter()
        .map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() })
        .collect::<Vec<_>>()
        .join(" ");
    let format_exe = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join(r"System32\format.com");
    let exe_w = crate::wide::wide(&format_exe);
    let params_w = crate::wide::wide(&param_str);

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
    if proc.is_invalid() {
        anyhow::bail!("Format process did not start");
    }
    unsafe { WaitForSingleObject(proc, INFINITE) };
    let mut exit_code = 1u32;
    let _ = unsafe { GetExitCodeProcess(proc, &mut exit_code) };
    let _ = unsafe { CloseHandle(proc) };
    if exit_code != 0 {
        anyhow::bail!("format.com exited with code {exit_code}");
    }
    Ok(())
}

/// Computes available drive letters (`Z` down to `D`) from a Win32 logical-drives bitmask. Pure.
pub fn free_drive_letters_from_mask(mask: u32) -> Vec<char> {
    (b'D'..=b'Z')
        .rev()
        .filter(|&b| (mask & (1u32 << (b - b'A'))) == 0)
        .map(|b| b as char)
        .collect()
}

/// Lists unused drive letters (`Z` down to `D`), matching Windows' Map Network Drive order.
pub fn free_drive_letters() -> Vec<char> {
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    let mask = unsafe { GetLogicalDrives() };
    free_drive_letters_from_mask(mask)
}

/// Lists currently mapped network drives (`Z:` -> `\\server\share`). Blocking — call off UI thread.
pub fn list_mapped_drives() -> Vec<MappedDrive> {
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows::Win32::Storage::FileSystem::GetLogicalDrives;
    use windows::core::{PCWSTR, PWSTR};

    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for b in b'A'..=b'Z' {
        if (mask & (1u32 << (b - b'A'))) == 0 {
            continue;
        }
        let letter = b as char;
        let local = crate::wide::wide(&format!("{letter}:"));
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        let rc = unsafe { WNetGetConnectionW(PCWSTR(local.as_ptr()), Some(PWSTR(buf.as_mut_ptr())), &mut len) };
        if rc.0 == 0 {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let remote = String::from_utf16_lossy(&buf[..end]);
            if !remote.is_empty() {
                out.push(MappedDrive { letter, remote });
            }
        }
    }
    out
}

/// Validates and normalizes an SMB UNC path (`\\server\share`). Pure.
pub fn validate_unc_path(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim().trim_matches('"').trim_end_matches('\\');
    if !trimmed.starts_with(r"\\") {
        anyhow::bail!("Enter a network path starting with \\\\server\\share");
    }
    let parts: Vec<&str> = trimmed[2..].split('\\').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        anyhow::bail!("Enter both server and share name (e.g. \\\\NAS\\Media)");
    }
    Ok(trimmed.to_string())
}

/// Maps `letter` (`'Z'`) to `unc` (`\\server\share`) via `WNetAddConnection2W`. Blocking — call off UI thread.
pub fn map_network_drive(
    letter: char,
    unc: &str,
    username: Option<&str>,
    password: Option<&str>,
    persistent: bool,
) -> anyhow::Result<()> {
    use windows::Win32::NetworkManagement::WNet::{
        CONNECT_UPDATE_PROFILE, NET_CONNECT_FLAGS, NETRESOURCEW, RESOURCETYPE_DISK, WNetAddConnection2W,
    };
    use windows::core::{PCWSTR, PWSTR};

    let up = letter.to_ascii_uppercase();
    if !up.is_ascii_alphabetic() {
        anyhow::bail!("Invalid drive letter");
    }
    let remote = validate_unc_path(unc)?;
    let mut local_w = crate::wide::wide(&format!("{up}:"));
    let mut remote_w = crate::wide::wide(&remote);
    let user_w = username.map(str::trim).filter(|s| !s.is_empty()).map(crate::wide::wide);
    let pass_w = password.filter(|s| !s.is_empty()).map(crate::wide::wide);

    let nr = NETRESOURCEW {
        dwType: RESOURCETYPE_DISK,
        lpLocalName: PWSTR(local_w.as_mut_ptr()),
        lpRemoteName: PWSTR(remote_w.as_mut_ptr()),
        ..Default::default()
    };
    let flags = if persistent { CONNECT_UPDATE_PROFILE } else { NET_CONNECT_FLAGS(0) };
    let rc = unsafe {
        WNetAddConnection2W(
            &nr,
            pass_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            user_w.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            flags,
        )
    };
    if rc.0 != 0 {
        anyhow::bail!("Windows network error {} while mapping {up}: to {remote}", rc.0);
    }
    Ok(())
}

/// Disconnects mapped drive `letter` via `WNetCancelConnection2W`. Blocking — call off UI thread.
pub fn disconnect_network_drive(letter: char, force: bool) -> anyhow::Result<()> {
    use windows::Win32::NetworkManagement::WNet::{CONNECT_UPDATE_PROFILE, WNetCancelConnection2W};
    use windows::core::PCWSTR;

    let up = letter.to_ascii_uppercase();
    let local_w = crate::wide::wide(&format!("{up}:"));
    let rc = unsafe { WNetCancelConnection2W(PCWSTR(local_w.as_ptr()), CONNECT_UPDATE_PROFILE, force) };
    if rc.0 != 0 {
        anyhow::bail!("Windows network error {} while disconnecting {up}:", rc.0);
    }
    Ok(())
}

/// Extracts the drive letter from a drive root path like `E:\` or `E:`. Pure.
pub fn drive_letter_of(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let b = s.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        Some((b[0] as char).to_ascii_uppercase())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_system_and_c_drive_from_formatting() {
        assert!(is_protected_drive_letter('C', 'C'));
        assert!(is_protected_drive_letter('c', 'D'));
        assert!(is_protected_drive_letter('D', 'D'));
        assert!(!is_protected_drive_letter('E', 'C'));
        assert!(is_protected_drive_letter('1', 'C'));
    }

    #[test]
    fn format_args_sanitize_label_and_reject_system_drive() {
        let bad = FormatOptions { letter: 'C', fs: FormatFs::Ntfs, label: "OS".into(), allocation_bytes: None, quick: true };
        assert!(build_format_args(&bad, 'C').is_err());

        let ok = FormatOptions {
            letter: 'e',
            fs: FormatFs::Fat32,
            label: "My:USB/Drive*LongName".into(),
            allocation_bytes: Some(4096),
            quick: true,
        };
        let args = build_format_args(&ok, 'C').unwrap();
        assert_eq!(args, vec!["E:", "/FS:FAT32", "/V:MyUSBDriveL", "/A:4096", "/Q", "/Y"]);
    }

    #[test]
    fn free_letters_and_unc_validation_work() {
        // C (bit 2) and Z (bit 25) occupied
        let mask = (1 << 2) | (1 << 25);
        let free = free_drive_letters_from_mask(mask);
        assert_eq!(free.first(), Some(&'Y'));
        assert_eq!(free.last(), Some(&'D'));
        assert!(!free.contains(&'Z'));

        assert_eq!(validate_unc_path(r"  \\NAS\Media\  ").unwrap(), r"\\NAS\Media");
        assert!(validate_unc_path(r"\\NAS").is_err());
        assert!(validate_unc_path(r"C:\Temp").is_err());
    }
}
