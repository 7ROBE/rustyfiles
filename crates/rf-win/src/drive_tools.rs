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

/// Strips characters illegal in Windows volume labels or `cmd.exe` command lines and truncates to the filesystem's limit. Pure.
pub fn sanitize_volume_label(raw: &str, fs: FormatFs) -> String {
    let illegal = |c: char| {
        matches!(
            c,
            '*' | '?' | '/' | '\\' | '|' | '.' | ',' | ';' | ':' | '+' | '=' | '[' | ']' | '<' | '>' | '"' | '&' | '%' | '^' | '!' | '`' | '\t' | '\r' | '\n'
        )
    };
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| !c.is_control() && !illegal(c))
        .take(fs.max_label_len())
        .collect();
    cleaned.trim_end().to_string()
}

fn format_alloc_flag(a: u32) -> anyhow::Result<String> {
    let s = match a {
        512 => "512",
        1024 => "1024",
        2048 => "2048",
        4096 => "4096",
        8192 => "8192",
        16384 => "16K",
        32768 => "32K",
        65536 => "64K",
        131072 => "128K",
        262144 => "256K",
        524288 => "512K",
        1048576 => "1M",
        _ => anyhow::bail!("Unsupported allocation unit size: {a}"),
    };
    Ok(format!("/A:{s}"))
}

/// Validates `opts` and builds the exact argument list for `format.com`. Pure.
pub fn build_format_args(opts: &FormatOptions, sys_drive: char) -> anyhow::Result<Vec<String>> {
    let letter = opts.letter.to_ascii_uppercase();
    if is_protected_drive_letter(letter, sys_drive) {
        anyhow::bail!("Refusing to format protected system drive {letter}:");
    }
    let mut args = vec![format!("{letter}:"), format!("/FS:{}", opts.fs.cli_name())];
    let label = sanitize_volume_label(&opts.label, opts.fs);
    if !label.is_empty() {
        args.push(format!("/V:{label}"));
    }
    if let Some(a) = opts.allocation_bytes {
        args.push(format_alloc_flag(a)?);
    }
    if opts.quick {
        args.push("/Q".into());
    }
    args.push("/X".into());
    args.push("/Y".into());
    Ok(args)
}

pub fn format_raw_args(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if let Some(label) = a.strip_prefix("/V:") {
                if label.contains(' ') {
                    format!("/V:\"{label}\"")
                } else {
                    a.clone()
                }
            } else if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn build_cmd_format_params(format_exe: &Path, args: &[String], log_path: &Path) -> String {
    let quoted_args = format_raw_args(args);
    format!(
        "/d /c \"\"{}\" {} > \"{}\" 2>&1\"",
        format_exe.display(),
        quoted_args,
        log_path.display()
    )
}

pub const FORMAT_RUN_ARG: &str = "--format-run";

fn encode_format_request(opts: &FormatOptions, log_path: &Path) -> String {
    let alloc = opts.allocation_bytes.map_or(String::new(), |a| a.to_string());
    let fs = match opts.fs {
        FormatFs::Ntfs => "NTFS",
        FormatFs::ExFat => "exFAT",
        FormatFs::Fat32 => "FAT32",
    };
    let clean_label = sanitize_volume_label(&opts.label, opts.fs);
    format!(
        "letter={}\nfs={fs}\nlabel={clean_label}\nalloc={alloc}\nquick={}\nlog={}\n",
        opts.letter.to_ascii_uppercase(),
        if opts.quick { 1 } else { 0 },
        log_path.display(),
    )
}

fn parse_format_request(text: &str) -> anyhow::Result<(FormatOptions, PathBuf)> {
    let mut letter = None;
    let mut fs = None;
    let mut label = String::new();
    let mut allocation_bytes = None;
    let mut quick = true;
    let mut log_path = None;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k {
            "letter" => letter = v.chars().next(),
            "fs" => {
                fs = match v {
                    "NTFS" => Some(FormatFs::Ntfs),
                    "exFAT" => Some(FormatFs::ExFat),
                    "FAT32" => Some(FormatFs::Fat32),
                    _ => None,
                };
            }
            "label" => label = v.to_string(),
            "alloc" if !v.is_empty() => allocation_bytes = v.parse::<u32>().ok(),
            "quick" => quick = v == "1",
            "log" if !v.is_empty() => log_path = Some(PathBuf::from(v)),
            _ => {}
        }
    }
    let letter = letter.ok_or_else(|| anyhow::anyhow!("Missing drive letter"))?;
    let fs = fs.ok_or_else(|| anyhow::anyhow!("Missing filesystem"))?;
    let log_path = log_path.ok_or_else(|| anyhow::anyhow!("Missing log path"))?;
    Ok((FormatOptions { letter, fs, label, allocation_bytes, quick }, log_path))
}

fn run_format_direct(opts: &FormatOptions, log_path: &Path) -> i32 {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    let args = match build_format_args(opts, system_drive_letter()) {
        Ok(a) => a,
        Err(e) => {
            let _ = std::fs::write(log_path, format!("{e}\n"));
            return 1;
        }
    };
    let sys_root = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let format_exe = sys_root.join(r"System32\format.com");
    let raw = format_raw_args(&args);
    match Command::new(&format_exe)
        .raw_arg(&raw)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(0x0800_0000)
        .output()
    {
        Ok(out) => {
            let mut combined = Vec::with_capacity(out.stdout.len() + out.stderr.len() + 1);
            combined.extend_from_slice(&out.stdout);
            if !out.stderr.is_empty() {
                if !combined.is_empty() && !combined.ends_with(b"\n") {
                    combined.push(b'\n');
                }
                combined.extend_from_slice(&out.stderr);
            }
            let _ = std::fs::write(log_path, combined);
            out.status.code().unwrap_or(1)
        }
        Err(e) => {
            let _ = std::fs::write(log_path, format!("Failed to run format.com: {e}\n"));
            1
        }
    }
}

pub fn run_format_request(req_path: &str) -> i32 {
    let p = PathBuf::from(req_path);
    let content = std::fs::read_to_string(&p);
    let _ = std::fs::remove_file(&p);
    let Ok(text) = content else {
        return 1;
    };
    let Ok((opts, log_path)) = parse_format_request(&text) else {
        return 1;
    };
    run_format_direct(&opts, &log_path)
}

fn current_process_elevated() -> bool {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret,
        );
        let _ = CloseHandle(token);
        ok.is_ok() && elev.TokenIsElevated != 0
    }
}

fn summarize_format_log(raw: &str) -> Option<String> {
    raw.split(['\r', '\n'])
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.ends_with("percent completed.") && !l.starts_with("The type of the file system"))
        .next_back()
        .map(|s| s.to_string())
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

pub fn format_volume(opts: &FormatOptions) -> anyhow::Result<()> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{PCWSTR, w};

    let _ = build_format_args(opts, system_drive_letter())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let log_path = std::env::temp_dir().join(format!("rf-fmt-{pid}-{stamp}.log"));
    let _ = std::fs::remove_file(&log_path);

    let exit_code = if current_process_elevated() {
        run_format_direct(opts, &log_path) as u32
    } else {
        let req_path = std::env::temp_dir().join(format!("rf-fmt-{pid}-{stamp}.req"));
        std::fs::write(&req_path, encode_format_request(opts, &log_path))?;
        let self_exe = std::env::current_exe().map_err(|e| {
            let _ = std::fs::remove_file(&req_path);
            let _ = std::fs::remove_file(&log_path);
            anyhow::anyhow!("Cannot locate rustyfiles.exe: {e}")
        })?;
        let param_str = format!("{FORMAT_RUN_ARG} \"{}\"", req_path.display());
        let exe_w = crate::wide::wide(&self_exe);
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
        if let Err(e) = unsafe { ShellExecuteExW(&mut sei) } {
            let _ = std::fs::remove_file(&req_path);
            let _ = std::fs::remove_file(&log_path);
            anyhow::bail!("Elevation cancelled or failed: {e}");
        }
        let proc = sei.hProcess;
        if proc.is_invalid() {
            let _ = std::fs::remove_file(&req_path);
            let _ = std::fs::remove_file(&log_path);
            anyhow::bail!("Format helper did not start");
        }
        unsafe { WaitForSingleObject(proc, INFINITE) };
        let mut code = 1u32;
        let _ = unsafe { GetExitCodeProcess(proc, &mut code) };
        let _ = unsafe { CloseHandle(proc) };
        let _ = std::fs::remove_file(&req_path);
        code
    };
    let log_text = std::fs::read(&log_path)
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let _ = std::fs::remove_file(&log_path);
    if exit_code != 0 {
        if let Some(detail) = log_text.as_deref().and_then(summarize_format_log) {
            anyhow::bail!("{detail}");
        }
        anyhow::bail!("Format exited with code {exit_code}");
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
        assert_eq!(args, vec!["E:", "/FS:FAT32", "/V:MyUSBDriveL", "/A:4096", "/Q", "/X", "/Y"]);

        let ok_64k = FormatOptions {
            letter: 'f',
            fs: FormatFs::ExFat,
            label: "New Volume & %TEMP%".into(),
            allocation_bytes: Some(65536),
            quick: true,
        };
        let args_64k = build_format_args(&ok_64k, 'C').unwrap();
        assert_eq!(args_64k, vec!["F:", "/FS:exFAT", "/V:New Volume", "/A:64K", "/Q", "/X", "/Y"]);
        let cmd = build_cmd_format_params(
            Path::new(r"C:\Windows\System32\format.com"),
            &args_64k,
            Path::new(r"C:\Users\D H O\AppData\Local\Temp\rf-fmt.log"),
        );
        assert!(cmd.starts_with("/d /c \"\"C:\\Windows\\System32\\format.com\" F: /FS:exFAT /V:\"New Volume\" /A:64K /Q /X /Y > \"C:\\Users\\D H O\\AppData\\Local\\Temp\\rf-fmt.log\" 2>&1\""));
        assert_eq!(format_raw_args(&args_64k), "F: /FS:exFAT /V:\"New Volume\" /A:64K /Q /X /Y");
        let log = Path::new(r"C:\Users\D H O\AppData\Local\Temp\rf-fmt-test.log");
        let enc = encode_format_request(&ok_64k, log);
        let (parsed, parsed_log) = parse_format_request(&enc).unwrap();
        assert_eq!(parsed.letter, 'F');
        assert_eq!(parsed.fs, FormatFs::ExFat);
        assert_eq!(parsed.label, "New Volume");
        assert_eq!(parsed.allocation_bytes, Some(65536));
        assert!(parsed.quick);
        assert_eq!(parsed_log, log);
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
