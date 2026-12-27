//! "rustyfiles in Open / Save dialogs": registers rustyfiles_dialog.dll (64-bit) and
//! rustyfiles_dialog_x86.dll (32-bit WOW64, under `WOW6432Node`) as the COM server of Windows'
//! FileOpenDialog and FileSaveDialog classes, per user (HKCU, no admin).
//! Apps running as administrator don't read per-user COM registrations and keep Windows' own dialog.

use windows_registry::CURRENT_USER;

pub const CLASSES: &str = r"Software\Classes";
pub const CLASSES_32: &str = r"Software\Classes\WOW6432Node";
pub const DLL_NAME: &str = "rustyfiles_dialog.dll";
pub const DLL_NAME_32: &str = "rustyfiles_dialog_x86.dll";
const CLSIDS: [&str; 2] = ["{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}", "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}"];

fn server_key(classes_root: &str, clsid: &str) -> String {
    format!(r"{classes_root}\CLSID\{clsid}\InprocServer32")
}

fn registered(classes_root: &str, clsid: &str) -> Option<String> {
    CURRENT_USER.open(server_key(classes_root, clsid)).and_then(|k| k.get_string("")).ok()
}

fn matches_name(path: &str, dll_name: &str) -> bool {
    path.to_lowercase().ends_with(dll_name)
}

fn ours(path: &str) -> bool {
    matches_name(path, DLL_NAME)
}

fn ours_32(path: &str) -> bool {
    matches_name(path, DLL_NAME_32)
}

/// Points both classes at `dll`.
pub fn enable(dll: &str, classes_root: &str) -> anyhow::Result<()> {
    anyhow::ensure!(std::path::Path::new(dll).exists(), "{dll} not found");
    for c in CLSIDS {
        let k = CURRENT_USER.create(server_key(classes_root, c))?;
        k.set_string("", dll)?;
        k.set_string("ThreadingModel", "Apartment")?;
    }
    Ok(())
}

/// Points both 32-bit (WOW64) classes under `classes_root` (typically [`CLASSES_32`]) at `dll_32`.
pub fn enable_32(dll_32: &str, classes_root_32: &str) -> anyhow::Result<()> {
    enable(dll_32, classes_root_32)
}

/// Removes our registrations (Windows' own dialog comes back); someone else's stays.
pub fn disable(classes_root: &str) -> anyhow::Result<()> {
    for c in CLSIDS {
        if registered(classes_root, c).is_some_and(|p| ours(&p)) {
            let _ = CURRENT_USER.remove_tree(format!(r"{classes_root}\CLSID\{c}"));
        }
    }
    Ok(())
}

/// Removes our 32-bit (WOW64) registrations; someone else's stays.
pub fn disable_32(classes_root_32: &str) -> anyhow::Result<()> {
    for c in CLSIDS {
        if registered(classes_root_32, c).is_some_and(|p| ours_32(&p)) {
            let _ = CURRENT_USER.remove_tree(format!(r"{classes_root_32}\CLSID\{c}"));
        }
    }
    Ok(())
}

/// The DLL paths the two classes are registered with now (ours or someone else's).
pub fn registered_paths(classes_root: &str) -> Vec<String> {
    CLSIDS.iter().filter_map(|c| registered(classes_root, c)).collect()
}

/// Whether either class is registered with our DLL (working or not).
pub fn any_ours(classes_root: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

/// Whether either 32-bit (WOW64) class is registered with our 32-bit DLL.
pub fn any_ours_32(classes_root_32: &str) -> bool {
    CLSIDS.iter().any(|c| registered(classes_root_32, c).is_some_and(|p| ours_32(&p)))
}

/// Removes a registration of ours whose DLL no longer exists: on it every app's Open/Save dialog fails, and some apps crash
/// (issue 82). Windows' own dialog comes back. True when it removed one.
pub fn drop_dangling(classes_root: &str) -> bool {
    let dangling = CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !std::path::Path::new(&p).exists()));
    dangling && disable(classes_root).is_ok()
}

/// Same dangling-registration guard for the 32-bit (WOW64) classes.
pub fn drop_dangling_32(classes_root_32: &str) -> bool {
    let dangling = CLSIDS.iter().any(|c| registered(classes_root_32, c).is_some_and(|p| ours_32(&p) && !std::path::Path::new(&p).exists()));
    dangling && disable_32(classes_root_32).is_ok()
}

pub fn is_enabled(classes_root: &str) -> bool {
    CLSIDS.iter().all(|c| registered(classes_root, c).is_some_and(|p| ours(&p)))
}

pub fn is_enabled_32(classes_root_32: &str) -> bool {
    CLSIDS.iter().all(|c| registered(classes_root_32, c).is_some_and(|p| ours_32(&p)))
}

/// While enabled: registers `dll` if the registration points anywhere else (a newer build, a
/// new install). True when it changed something.
pub fn point_to(dll: &str, classes_root: &str) -> bool {
    let differs = CLSIDS.iter().any(|c| registered(classes_root, c).is_none_or(|p| !p.eq_ignore_ascii_case(dll)));
    is_enabled(classes_root) && differs && enable(dll, classes_root).is_ok()
}

/// While 32-bit registration is enabled: repoints it to `dll_32` when the path changed.
pub fn point_to_32(dll_32: &str, classes_root_32: &str) -> bool {
    let differs = CLSIDS.iter().any(|c| registered(classes_root_32, c).is_none_or(|p| !p.eq_ignore_ascii_case(dll_32)));
    is_enabled_32(classes_root_32) && differs && enable_32(dll_32, classes_root_32).is_ok()
}

/// While enabled, a DLL that moved (reinstalled elsewhere, rebuilt) would leave every app's
/// file dialog broken: point the registration at `dll`. True when it changed something.
pub fn heal(dll: &str, classes_root: &str) -> bool {
    let stale = CLSIDS.iter().any(|c| registered(classes_root, c).is_some_and(|p| ours(&p) && !p.eq_ignore_ascii_case(dll) && !std::path::Path::new(&p).exists()));
    stale && std::path::Path::new(dll).exists() && enable(dll, classes_root).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_disable_heal_in_scratch_key() {
        let root = format!(r"Software\rustyfiles-dlg-test-{}\Classes", std::process::id());
        let dir = std::env::temp_dir().join(format!("rf-dlg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll = dll.to_string_lossy().into_owned();
        assert!(!is_enabled(&root));
        enable(&dll, &root).unwrap();
        assert!(is_enabled(&root));
        assert_eq!(CURRENT_USER.open(server_key(&root, CLSIDS[1])).unwrap().get_string("ThreadingModel").unwrap(), "Apartment");
        // the DLL moved: heal points at the new one
        let moved = dir.join("yeni").join(DLL_NAME);
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&dll, &moved).unwrap();
        let moved = moved.to_string_lossy().into_owned();
        assert!(heal(&moved, &root));
        assert_eq!(registered(&root, CLSIDS[0]).as_deref(), Some(moved.as_str()));
        assert!(!heal(&moved, &root));
        // the DLL vanished (a virus scanner, a broken update): the registration goes rather than breaking every app's dialog
        assert!(!drop_dangling(&root));
        std::fs::remove_file(&moved).unwrap();
        assert!(drop_dangling(&root));
        assert!(!any_ours(&root) && registered_paths(&root).is_empty());
        std::fs::write(&moved, b"x").unwrap();
        enable(&moved, &root).unwrap();
        disable(&root).unwrap();
        assert!(!is_enabled(&root));
        // someone else's server stays
        let k = CURRENT_USER.create(server_key(&root, CLSIDS[0])).unwrap();
        k.set_string("", r"C:\Other\dialog.dll").unwrap();
        disable(&root).unwrap();
        assert!(registered(&root, CLSIDS[0]).is_some());

        // 32-bit WOW6432Node lifecycle in its own scratch root.
        let root32 = format!(r"{root}\WOW6432Node");
        let dll32 = dir.join(DLL_NAME_32);
        std::fs::write(&dll32, b"x86").unwrap();
        let dll32_s = dll32.to_string_lossy().into_owned();
        assert!(!is_enabled_32(&root32));
        enable_32(&dll32_s, &root32).unwrap();
        assert!(is_enabled_32(&root32) && any_ours_32(&root32));
        assert!(!drop_dangling_32(&root32));
        std::fs::remove_file(&dll32).unwrap();
        assert!(drop_dangling_32(&root32) && !is_enabled_32(&root32));
        std::fs::write(&dll32, b"x86").unwrap();
        enable_32(&dll32_s, &root32).unwrap();
        disable_32(&root32).unwrap();
        assert!(!any_ours_32(&root32));

        let _ = CURRENT_USER.remove_tree(format!(r"Software\rustyfiles-dlg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
