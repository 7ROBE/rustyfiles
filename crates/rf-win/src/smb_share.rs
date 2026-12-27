//! Native SMB folder sharing (`NetShareEnum` / `NetShareAdd` / `NetShareDel`) for the Properties
//! window's Sharing tab. Elevates cleanly via [`crate::elevate_ops`] when administrator rights are
//! required, with zero dependency on `SHObjectProperties` or Explorer.

use std::path::Path;

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::NetworkManagement::NetManagement::{MAX_PREFERRED_LENGTH, NetApiBufferFree};
use windows::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows::Win32::Security::PSECURITY_DESCRIPTOR;
use windows::Win32::Storage::FileSystem::{
    ACCESS_ALL, NetShareAdd, NetShareDel, NetShareEnum, SHARE_INFO_2, SHARE_INFO_502, STYPE_DISKTREE, STYPE_SPECIAL,
};
use windows::core::{PCWSTR, PWSTR};

use crate::wide::{from_wide, wide};

/// One active SMB share pointing at a local folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareEntry {
    pub name: String,
    pub path: String,
    pub remark: String,
    pub unc: String,
}

/// Validates a user-created SMB share name: 1..=80 characters, no reserved characters, and never
/// ending in `$` (protects Windows' built-in administrative shares `C$`, `ADMIN$`, `IPC$`). Pure.
pub fn valid_share_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed != name || trimmed.len() > 80 || trimmed.ends_with('$') {
        return false;
    }
    !trimmed.chars().any(|c| {
        c.is_control()
            || matches!(c, '\\' | '/' | '"' | '[' | ']' | ':' | '|' | '<' | '>' | '+' | '=' | ';' | ',' | '?' | '*')
    })
}

/// Formats `\\<COMPUTERNAME>\<share>` for display and clipboard copy. Pure.
pub fn unc_path_for(computer: &str, share: &str) -> String {
    let host = if computer.is_empty() { "localhost" } else { computer };
    format!(r"\\{host}\{share}")
}

/// Formats `\\<this PC>\<share>`.
pub fn unc_path(share: &str) -> String {
    let pc = std::env::var("COMPUTERNAME").unwrap_or_default();
    unc_path_for(&pc, share)
}

fn norm_dir(p: &str) -> String {
    let s = p.replace('/', "\\");
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.trim_end_matches('\\').to_ascii_lowercase()
}

/// Lists all non-special local SMB disk shares whose local path matches `dir`. Blocking — off UI thread.
pub fn shares_for_dir(dir: &Path) -> Vec<ShareEntry> {
    let target = norm_dir(&dir.to_string_lossy());
    let mut out = Vec::new();
    let mut buf: *mut u8 = std::ptr::null_mut();
    let (mut read, mut total, mut resume) = (0u32, 0u32, 0u32);
    let status = unsafe {
        NetShareEnum(PCWSTR::null(), 2, &mut buf, MAX_PREFERRED_LENGTH, &mut read, &mut total, Some(&mut resume))
    };
    if status != 0 || buf.is_null() {
        return out;
    }
    unsafe {
        let entries = std::slice::from_raw_parts(buf as *const SHARE_INFO_2, read as usize);
        for info in entries {
            let stype = info.shi2_type.0;
            if stype & STYPE_SPECIAL.0 != 0 || (stype & 0x0FFF_FFFF) != STYPE_DISKTREE.0 {
                continue;
            }
            let name = pwstr_to_string(info.shi2_netname);
            let path = pwstr_to_string(info.shi2_path);
            let remark = pwstr_to_string(info.shi2_remark);
            if !name.is_empty() && !name.ends_with('$') && norm_dir(&path) == target {
                let unc = unc_path(&name);
                out.push(ShareEntry { name, path, remark, unc });
            }
        }
        let _ = NetApiBufferFree(Some(buf.cast()));
    }
    out
}

unsafe fn pwstr_to_string(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let mut n = 0usize;
        while *p.0.add(n) != 0 {
            n += 1;
        }
        from_wide(std::slice::from_raw_parts(p.0, n))
    }
}

/// Creates a new SMB folder share for `dir`. Automatically elevates via [`crate::elevate_ops`]
/// when `NetShareAdd` returns `ERROR_ACCESS_DENIED (5)`. Blocking — off UI thread.
pub fn add_share(dir: &Path, name: &str, remark: &str, read_only: bool) -> Result<()> {
    anyhow::ensure!(valid_share_name(name), "invalid share name");
    anyhow::ensure!(dir.is_dir(), "folder does not exist");
    let sddl = if read_only { "D:(A;;0x1200a9;;;WD)(A;;FA;;;BA)" } else { "D:(A;;FA;;;WD)(A;;FA;;;BA)" };
    let w_sddl = wide(sddl);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(w_sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
            .map_err(|e| anyhow!("security descriptor: {e}"))?;
    }
    let mut w_name = wide(name);
    let mut w_remark = wide(remark);
    let mut w_path = wide(dir);
    let info = SHARE_INFO_502 {
        shi502_netname: PWSTR(w_name.as_mut_ptr()),
        shi502_type: STYPE_DISKTREE,
        shi502_remark: PWSTR(w_remark.as_mut_ptr()),
        shi502_permissions: ACCESS_ALL,
        shi502_max_uses: u32::MAX,
        shi502_current_uses: 0,
        shi502_path: PWSTR(w_path.as_mut_ptr()),
        shi502_passwd: PWSTR::null(),
        shi502_reserved: 0,
        shi502_security_descriptor: sd,
    };
    let mut parm_err = 0u32;
    let status = unsafe { NetShareAdd(PCWSTR::null(), 502, &info as *const _ as *const u8, Some(&mut parm_err)) };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(sd.0)));
    }
    if status == 0 {
        return Ok(());
    }
    if status == 5 {
        match crate::elevate_ops::run(crate::elevate_ops::ElevOp::ShareAdd {
            path: dir.to_path_buf(),
            name: name.to_string(),
            remark: remark.to_string(),
            read_only,
        }) {
            crate::elevate_ops::ElevOutcome::Done => return Ok(()),
            crate::elevate_ops::ElevOutcome::Declined => return Err(anyhow!("cancelled")),
            crate::elevate_ops::ElevOutcome::Failed(m) => return Err(anyhow!("{m}")),
            crate::elevate_ops::ElevOutcome::Unavailable => {}
        }
    }
    Err(anyhow!("could not share folder (error {status})"))
}

/// Removes an existing user-created SMB share (`NetShareDel`), elevating via [`crate::elevate_ops`]
/// when `ERROR_ACCESS_DENIED (5)`. Refuses built-in `$` administrative shares.
pub fn remove_share(name: &str) -> Result<()> {
    anyhow::ensure!(valid_share_name(name), "invalid or protected share name");
    let w_name = wide(name);
    let status = unsafe { NetShareDel(PCWSTR::null(), PCWSTR(w_name.as_ptr()), Some(0)) };
    if status == 0 {
        return Ok(());
    }
    if status == 5 {
        match crate::elevate_ops::run(crate::elevate_ops::ElevOp::ShareDel { name: name.to_string() }) {
            crate::elevate_ops::ElevOutcome::Done => return Ok(()),
            crate::elevate_ops::ElevOutcome::Declined => return Err(anyhow!("cancelled")),
            crate::elevate_ops::ElevOutcome::Failed(m) => return Err(anyhow!("{m}")),
            crate::elevate_ops::ElevOutcome::Unavailable => {}
        }
    }
    Err(anyhow!("could not stop sharing (error {status})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_name_validation_blocks_admin_and_invalid_names() {
        assert!(valid_share_name("Media"));
        assert!(valid_share_name("My Shared Folder"));
        assert!(!valid_share_name(""));
        assert!(!valid_share_name("  spaced "));
        assert!(!valid_share_name("C$"));
        assert!(!valid_share_name("ADMIN$"));
        assert!(!valid_share_name("bad\\name"));
        assert!(!valid_share_name("bad*name"));
        assert!(!valid_share_name(&"a".repeat(81)));
    }

    #[test]
    fn unc_path_formats_computer_and_share() {
        assert_eq!(unc_path_for("DESKTOP-PC", "Photos"), r"\\DESKTOP-PC\Photos");
        assert_eq!(unc_path_for("", "Photos"), r"\\localhost\Photos");
    }

    #[test]
    fn shares_for_nonexistent_dir_returns_empty() {
        assert!(shares_for_dir(Path::new(r"C:\definitely\not\shared\rf-test")).is_empty());
    }
}
