//! Pure-Rust Invisible Window Borders service (Windhawk `invisible-borders` parity, zero DLL injection).
//!
//! Uses Windows 11's cross-process `DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE)`
//! driven by an event-based `SetWinEventHook` message pump (0% idle CPU) to strip the 1px window
//! border color while keeping native rounded corners intact.
//!
//! Also supports a coordinated active-window border override (`set_active_override`) so Drop 5B's
//! tiling manager can highlight the focused tiled window cleanly while all other windows stay
//! borderless. Cleanly restores `DWMWA_COLOR_DEFAULT` on disable or shutdown.

use std::collections::HashSet;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_COLOR_NONE, DwmSetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND, EnumWindows,
    GWL_EXSTYLE, GWL_STYLE, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindow,
    IsWindowVisible, MSG, OBJID_WINDOW, PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_QUIT, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};
use windows::core::BOOL;

/// Default excluded process names (matches Windhawk's `invisible-borders`: Visual Studio's custom
/// chrome relies on its frame border).
pub const DEFAULT_EXCLUDED: &[&str] = &["devenv.exe"];

struct Service {
    enabled: bool,
    exclusions: Vec<String>,
    styled: HashSet<isize>,
    active_override: Option<(isize, u32)>,
    thread: Option<JoinHandle<()>>,
    thread_id: u32,
}

static SVC: OnceLock<Mutex<Service>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);

fn svc() -> &'static Mutex<Service> {
    SVC.get_or_init(|| {
        Mutex::new(Service {
            enabled: false,
            exclusions: DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect(),
            styled: HashSet::new(),
            active_override: None,
            thread: None,
            thread_id: 0,
        })
    })
}

/// Parses a comma- or newline-separated exclusion list into lowercase `.exe` names. Pure.
pub fn parse_exclusions(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c| c == ',' || c == ';' || c == '\n' || c == '\r') {
        let s = part.trim().to_ascii_lowercase();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Pure eligibility rule deciding whether a window should receive `DWMWA_COLOR_NONE`.
pub fn should_hide_border(
    style: u32,
    ex_style: u32,
    is_shell_win: bool,
    exe_name: Option<&str>,
    exclusions: &[String],
) -> bool {
    if is_shell_win {
        return false;
    }
    if style & WS_CHILD.0 != 0 || ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    // Only top-level framed windows carry a DWM accent border.
    if style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0 {
        return false;
    }
    if let Some(exe) = exe_name {
        let lower = exe.to_ascii_lowercase();
        if exclusions.iter().any(|ex| ex.eq_ignore_ascii_case(&lower)) {
            return false;
        }
    }
    true
}

fn set_border_attr(h: isize, color: u32) -> bool {
    if h == 0 {
        return false;
    }
    let hwnd = HWND(h as *mut _);
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return false;
    }
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &color as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    }
}

fn exe_name_of_hwnd(h: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    crate::tasklist::exe_of(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn evaluate_hwnd(raw: isize) {
    if raw == 0 {
        return;
    }
    let h = HWND(raw as *mut _);
    if !unsafe { IsWindow(Some(h)) }.as_bool() || !unsafe { IsWindowVisible(h) }.as_bool() {
        return;
    }
    let (enabled, exclusions, active_override) = {
        let s = svc().lock();
        if !s.enabled {
            return;
        }
        (s.enabled, s.exclusions.clone(), s.active_override)
    };
    if !enabled {
        return;
    }
    // If tiling explicitly owns the active border for this HWND, apply its override color instead.
    if let Some((ov_hwnd, ov_color)) = active_override {
        if ov_hwnd == raw {
            if set_border_attr(raw, ov_color) {
                svc().lock().styled.insert(raw);
            }
            return;
        }
    }
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    let is_shell = crate::switcher::is_shell_window(raw);
    let exe = exe_name_of_hwnd(h);
    if should_hide_border(style, ex_style, is_shell, exe.as_deref(), &exclusions) {
        if set_border_attr(raw, DWMWA_COLOR_NONE) {
            svc().lock().styled.insert(raw);
        }
    }
}

fn sweep_all_windows() {
    unsafe extern "system" fn cb(hwnd: HWND, _: LPARAM) -> BOOL {
        evaluate_hwnd(hwnd.0 as isize);
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(0));
    }
}

unsafe extern "system" fn winevent_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || id_child != 0 || hwnd.0.is_null() {
        return;
    }
    let raw = hwnd.0 as isize;
    if event == EVENT_OBJECT_DESTROY {
        svc().lock().styled.remove(&raw);
        return;
    }
    if event == EVENT_OBJECT_SHOW || event == EVENT_SYSTEM_FOREGROUND {
        evaluate_hwnd(raw);
    }
}

fn start_hook_thread() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = std::thread::Builder::new().name("rf-winborders".into()).spawn(|| {
        let tid = unsafe { GetCurrentThreadId() };
        THREAD_ID.store(tid, Ordering::SeqCst);
        svc().lock().thread_id = tid;

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let h_show = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(winevent_proc), 0, 0, flags) };
        let h_fg = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(winevent_proc), 0, 0, flags) };
        let h_dest = unsafe { SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(winevent_proc), 0, 0, flags) };

        sweep_all_windows();

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        for hook in [h_show, h_fg, h_dest] {
            if !hook.is_invalid() {
                unsafe {
                    let _ = UnhookWinEvent(hook);
                }
            }
        }
        THREAD_ID.store(0, Ordering::SeqCst);
        RUNNING.store(false, Ordering::SeqCst);
    });
    if let Ok(h) = handle {
        svc().lock().thread = Some(h);
    } else {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn stop_hook_thread() {
    let (tid, join) = {
        let mut s = svc().lock();
        let tid = THREAD_ID.load(Ordering::SeqCst);
        s.thread_id = 0;
        (tid, s.thread.take())
    };
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(j) = join {
        let _ = j.join();
    }
}

fn restore_all_styled() {
    let styled: Vec<isize> = {
        let mut s = svc().lock();
        s.styled.drain().collect()
    };
    for h in styled {
        set_border_attr(h, DWMWA_COLOR_DEFAULT);
    }
}

/// Synchronizes the Invisible Window Borders service with Settings (`win_invisible_borders` &
/// exclusion list). Non-blocking: starts/stops the background `SetWinEventHook` thread and restores
/// default DWM borders cleanly when disabled.
pub fn sync(enabled: bool, raw_exclusions: &str) {
    let mut exclusions = parse_exclusions(raw_exclusions);
    if raw_exclusions.trim().is_empty() {
        exclusions = DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect();
    }
    let changed = {
        let mut s = svc().lock();
        let changed = s.enabled != enabled || s.exclusions != exclusions;
        s.enabled = enabled;
        s.exclusions = exclusions;
        changed
    };
    if !changed && (enabled == RUNNING.load(Ordering::Relaxed)) {
        return;
    }
    if !enabled {
        stop_hook_thread();
        restore_all_styled();
    } else if !RUNNING.load(Ordering::Relaxed) {
        start_hook_thread();
    } else {
        // Exclusions changed while running: restore then re-sweep cleanly on a worker thread.
        std::thread::spawn(|| {
            restore_all_styled();
            sweep_all_windows();
        });
    }
}

/// Sets or clears an explicit active-window border color override (used by Drop 5B's Tiling
/// Manager so the focused tiled window shows an accent ring while inactive windows stay borderless).
pub fn set_active_override(target: Option<(isize, u32)>) {
    let (prev, enabled) = {
        let mut s = svc().lock();
        let prev = s.active_override;
        s.active_override = target;
        (prev, s.enabled)
    };
    if let Some((old_h, _)) = prev {
        if target.map(|(h, _)| h) != Some(old_h) {
            if enabled {
                evaluate_hwnd(old_h);
            } else {
                set_border_attr(old_h, DWMWA_COLOR_DEFAULT);
            }
        }
    }
    if let Some((new_h, color)) = target {
        if set_border_attr(new_h, color) {
            svc().lock().styled.insert(new_h);
        }
    }
}

/// Clean shutdown on shell exit: stops the hook thread and restores default DWM borders.
pub fn shutdown() {
    {
        let mut s = svc().lock();
        s.enabled = false;
        s.active_override = None;
    }
    stop_hook_thread();
    restore_all_styled();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_respects_frame_shell_tool_and_exclusions() {
        let ex = parse_exclusions("devenv.exe, Discord.exe");
        let normal = WS_CAPTION.0 | WS_THICKFRAME.0;
        assert!(should_hide_border(normal, 0, false, Some("notepad.exe"), &ex));
        assert!(!should_hide_border(normal, 0, false, Some("DEVENV.EXE"), &ex));
        assert!(!should_hide_border(normal, 0, false, Some("discord.exe"), &ex));
        assert!(!should_hide_border(normal, 0, true, Some("rustyfiles.exe"), &ex), "shell windows skipped");
        assert!(!should_hide_border(normal, WS_EX_TOOLWINDOW.0, false, Some("tool.exe"), &ex), "tool windows skipped");
        assert!(!should_hide_border(normal | WS_CHILD.0, 0, false, Some("child.exe"), &ex), "child windows skipped");
        assert!(!should_hide_border(0, 0, false, Some("borderless.exe"), &ex), "frameless popups skipped");
    }

    #[test]
    fn parse_exclusions_trims_dedupes_and_lowercases() {
        assert_eq!(parse_exclusions(" devenv.exe, OBS64.exe; devenv.exe\n "), vec!["devenv.exe", "obs64.exe"]);
    }
}
