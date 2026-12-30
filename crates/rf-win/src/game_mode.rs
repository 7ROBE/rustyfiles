//! Smart Focus / Game Mode controller (`rf-win`).
//!
//! Detects full-screen games (or user-listed apps) without spawning any extra thread and cleanly
//! engages/restores:
//! - HyperGlass screen-capture pause (`crate::glass::set_paused(true)`) for zero GPU/CPU overhead
//! - Do Not Disturb flag (`is_dnd_active()`) suppressing RustyFiles toast banners during gameplay
//! - Optional Windows High Performance power scheme switch, restoring the user's prior plan on exit.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
use windows::Win32::System::Power::{PowerGetActiveScheme, PowerSetActiveScheme};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Shell::{
    QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect, GetWindowThreadProcessId,
};
use windows::core::{GUID, PWSTR};

/// Windows High Performance power scheme GUID (`8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c`).
const GUID_HIGH_PERFORMANCE: GUID = GUID::from_u128(0x8c5e7fda_e8bf_4a96_9a85_a6e23a8c635c);

/// User configuration mirrored from `rf-settings`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameModeConfig {
    pub enabled: bool,
    pub pause_glass: bool,
    pub dnd: bool,
    pub switch_power_plan: bool,
    /// Optional comma-separated process executable names (e.g. `"cs2.exe, obs64.exe"`).
    pub extra_apps: String,
}

#[derive(Default)]
struct ActiveState {
    active: bool,
    paused_glass: bool,
    previous_scheme: Option<GUID>,
}

static STATE: Mutex<ActiveState> = Mutex::new(ActiveState {
    active: false,
    paused_glass: false,
    previous_scheme: None,
});
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DND_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Returns `true` while Smart Focus / Game Mode is currently active.
#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Returns `true` while Game Mode is suppressing toast notifications (Do Not Disturb).
#[inline]
pub fn is_dnd_active() -> bool {
    DND_ACTIVE.load(Ordering::Relaxed)
}

/// Pure matcher checking whether `exe_name` matches any comma-separated entry in `list`.
pub fn matches_app_list(exe_name: &str, list: &str) -> bool {
    let needle = exe_name.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let needle_stem = needle.strip_suffix(".exe").unwrap_or(&needle);
    list.split([',', ';', '\n']).any(|raw| {
        let entry = raw.trim().to_ascii_lowercase();
        if entry.is_empty() {
            return false;
        }
        let stem = entry.strip_suffix(".exe").unwrap_or(&entry);
        entry == needle || stem == needle_stem
    })
}

fn foreground_exe_name() -> Option<String> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || fg == unsafe { GetShellWindow() } || fg == unsafe { GetDesktopWindow() } {
        return None;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    let _ = unsafe { CloseHandle(h) };
    if !ok || len == 0 {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    full.rsplit(['\\', '/']).next().map(str::to_string)
}

fn is_foreground_fullscreen_app() -> bool {
    if let Ok(state) = unsafe { SHQueryUserNotificationState() }
        && (state == QUNS_RUNNING_D3D_FULL_SCREEN || state == QUNS_BUSY)
    {
        return true;
    }
    let fg: HWND = unsafe { GetForegroundWindow() };
    if fg.0.is_null() || fg == unsafe { GetShellWindow() } || fg == unsafe { GetDesktopWindow() } {
        return false;
    }
    // Never treat our own RustyFiles windows as games.
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
    if pid == std::process::id() {
        return false;
    }
    let mut wr = RECT::default();
    if unsafe { GetWindowRect(fg, &mut wr) }.is_err() {
        return false;
    }
    let mon = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
        return false;
    }
    let m = mi.rcMonitor;
    wr.left <= m.left && wr.top <= m.top && wr.right >= m.right && wr.bottom >= m.bottom
}

fn read_active_power_scheme() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let err = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if err.0 != 0 || ptr.is_null() {
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(ptr.cast())));
    }
    Some(guid)
}

fn apply_power_scheme(guid: &GUID) -> bool {
    unsafe { PowerSetActiveScheme(None, Some(guid)) }.0 == 0
}

/// Evaluates current foreground state against `cfg` and engages/restores Game Mode as needed.
/// Returns `Some(true)` on entering Game Mode, `Some(false)` on exiting, `None` if unchanged.
pub fn sync(cfg: &GameModeConfig) -> Option<bool> {
    let want_active = cfg.enabled
        && !crate::power_gate::is_sleeping()
        && (is_foreground_fullscreen_app()
            || (!cfg.extra_apps.trim().is_empty()
                && foreground_exe_name().is_some_and(|name| matches_app_list(&name, &cfg.extra_apps))));

    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if want_active == st.active {
        // Keep runtime toggles in sync if user edited sub-switches while already in Game Mode.
        if st.active {
            DND_ACTIVE.store(cfg.dnd, Ordering::Release);
            if cfg.pause_glass != st.paused_glass {
                crate::glass::set_paused(cfg.pause_glass);
                st.paused_glass = cfg.pause_glass;
            }
        }
        return None;
    }

    if want_active {
        st.active = true;
        ACTIVE.store(true, Ordering::Release);
        DND_ACTIVE.store(cfg.dnd, Ordering::Release);
        if cfg.pause_glass {
            crate::glass::set_paused(true);
            st.paused_glass = true;
        }
        if cfg.switch_power_plan {
            if let Some(prev) = read_active_power_scheme()
                && prev != GUID_HIGH_PERFORMANCE
                && apply_power_scheme(&GUID_HIGH_PERFORMANCE)
            {
                st.previous_scheme = Some(prev);
            }
        }
        log::info!(
            "game_mode: engaged (pause_glass={}, dnd={}, power_plan={})",
            st.paused_glass,
            cfg.dnd,
            st.previous_scheme.is_some()
        );
        Some(true)
    } else {
        st.active = false;
        ACTIVE.store(false, Ordering::Release);
        DND_ACTIVE.store(false, Ordering::Release);
        if st.paused_glass {
            crate::glass::set_paused(false);
            st.paused_glass = false;
        }
        if let Some(prev) = st.previous_scheme.take() {
            let _ = apply_power_scheme(&prev);
        }
        log::info!("game_mode: restored normal desktop state");
        Some(false)
    }
}

/// Guaranteed cleanup on shell shutdown or feature disable.
pub fn shutdown() {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.active = false;
    ACTIVE.store(false, Ordering::Release);
    DND_ACTIVE.store(false, Ordering::Release);
    if st.paused_glass {
        crate::glass::set_paused(false);
        st.paused_glass = false;
    }
    if let Some(prev) = st.previous_scheme.take() {
        let _ = apply_power_scheme(&prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_list_matches_case_insensitively_with_or_without_exe() {
        assert!(matches_app_list("CS2.exe", "valorant.exe, cs2, obs64.exe"));
        assert!(matches_app_list("obs64.exe", "obs64.exe;eldenring.exe"));
        assert!(!matches_app_list("explorer.exe", "cs2.exe, valorant.exe"));
        assert!(!matches_app_list("", "cs2.exe"));
    }
}
