//! Hyprland / macOS-style Global Scratchpad floating window (`rf-win`).
//!
//! Lets the user designate any window (`Win+Shift+~`) as their instant scratchpad and toggle it
//! (`Win+~`) as a centered floating overlay (`72% × 74%` of the active monitor's work area) over
//! any virtual desktop, then hide it cleanly back out of the way. Persists a crash-recovery
//! journal whenever the scratchpad window is hidden so no window can ever be orphaned.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextW, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindow,
    IsWindowVisible, SW_RESTORE, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowPos, ShowWindow,
};

use crate::dock::layout::Rect;
use crate::switcher::is_shell_window;

#[derive(Default)]
struct State {
    hwnd: Option<isize>,
    hidden: bool,
    previous_fg: Option<isize>,
    journal_path: Option<PathBuf>,
}

static STATE: Mutex<State> = Mutex::new(State {
    hwnd: None,
    hidden: false,
    previous_fg: None,
    journal_path: None,
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToggleOutcome {
    Shown(String),
    Hidden(String),
    Unassigned,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AssignOutcome {
    Assigned(String),
    Cleared(String),
    Rejected,
}

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn is_alive(h: isize) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd_of(h))) }.as_bool()
}

fn title_of(h: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(hwnd_of(h), &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn write_journal(path: Option<&Path>, hidden_hwnd: Option<isize>) {
    let Some(p) = path else { return };
    match hidden_hwnd {
        Some(h) if h != 0 => {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(p, format!("{h}\n"));
        }
        _ => {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Computes the centered floating overlay rectangle (`72% × 74%`, clamped neatly inside `work`). Pure.
pub fn floating_rect(work: Rect) -> Rect {
    let ww = work.width().max(320);
    let wh = work.height().max(240);
    let w = ((ww as f32 * 0.72).round() as i32).clamp(480.min(ww), (ww - 32).max(320));
    let h = ((wh as f32 * 0.74).round() as i32).clamp(360.min(wh), (wh - 32).max(240));
    let left = work.left + (ww - w) / 2;
    let top = work.top + (wh - h) / 2;
    Rect::new(left, top, left + w, top + h)
}

/// Initializes crash-recovery journal and unhides any window left hidden by a prior crash.
pub fn init(journal_path: PathBuf) {
    if let Ok(text) = std::fs::read_to_string(&journal_path) {
        if let Ok(h) = text.trim().parse::<isize>()
            && is_alive(h)
        {
            log::info!("scratchpad: recovering hidden window {h:#x} from prior journal");
            unsafe {
                let _ = SetWindowPos(
                    hwnd_of(h),
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
                );
            }
        }
        let _ = std::fs::remove_file(&journal_path);
    }
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.journal_path = Some(journal_path);
}

/// Restores any hidden scratchpad window cleanly on shell shutdown or setting disable.
pub fn shutdown() {
    let (to_show, path) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let h = st.hwnd.take().filter(|_| st.hidden);
        st.hidden = false;
        st.previous_fg = None;
        (h, st.journal_path.clone())
    };
    if let Some(h) = to_show && is_alive(h) {
        unsafe {
            let _ = SetWindowPos(
                hwnd_of(h),
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
    write_journal(path.as_deref(), None);
}

/// Assigns the current foreground window as the global scratchpad (`Win+Shift+~`).
/// Calling it while the assigned scratchpad is already focused unassigns it cleanly.
pub fn assign_foreground() -> AssignOutcome {
    let fg = crate::dock::foreground_root();
    if fg == 0 || !is_alive(fg) || is_shell_window(fg) {
        return AssignOutcome::Rejected;
    }
    let title = title_of(fg);
    let (old_hidden, path, outcome) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if st.hwnd == Some(fg) {
            st.hwnd = None;
            st.hidden = false;
            st.previous_fg = None;
            (None, st.journal_path.clone(), AssignOutcome::Cleared(title))
        } else {
            let prev_hidden = st.hwnd.filter(|_| st.hidden);
            st.hwnd = Some(fg);
            st.hidden = false;
            (prev_hidden, st.journal_path.clone(), AssignOutcome::Assigned(title))
        }
    };
    if let Some(old) = old_hidden && is_alive(old) {
        unsafe {
            let _ = SetWindowPos(
                hwnd_of(old),
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
    if matches!(outcome, AssignOutcome::Cleared(_)) {
        unsafe {
            let _ = SetWindowPos(
                hwnd_of(fg),
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }
    write_journal(path.as_deref(), None);
    outcome
}

/// Toggles the assigned scratchpad window (`Win+~`).
pub fn toggle() -> ToggleOutcome {
    let cur_fg = unsafe { GetForegroundWindow() }.0 as isize;
    let cur_fg_root = crate::dock::foreground_root();

    let (target, journal_path, should_hide, restore_fg) = {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = st.hwnd else {
            return ToggleOutcome::Unassigned;
        };
        if !is_alive(h) {
            st.hwnd = None;
            st.hidden = false;
            let p = st.journal_path.clone();
            drop(st);
            write_journal(p.as_deref(), None);
            return ToggleOutcome::Unassigned;
        }
        let visible = unsafe { IsWindowVisible(hwnd_of(h)) }.as_bool();
        let focused = cur_fg == h || cur_fg_root == h;
        if visible && focused && !st.hidden {
            st.hidden = true;
            let restore = st.previous_fg.take();
            (h, st.journal_path.clone(), true, restore)
        } else {
            if cur_fg_root != 0 && cur_fg_root != h && !is_shell_window(cur_fg_root) {
                st.previous_fg = Some(cur_fg_root);
            }
            st.hidden = false;
            (h, st.journal_path.clone(), false, None)
        }
    };

    let title = title_of(target);
    if should_hide {
        write_journal(journal_path.as_deref(), Some(target));
        unsafe {
            let _ = SetWindowPos(
                hwnd_of(target),
                None,
                0,
                0,
                0,
                0,
                SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
            );
        }
        if let Some(prev) = restore_fg && is_alive(prev) {
            crate::window::bring_to_front_quietly(prev);
        }
        ToggleOutcome::Hidden(title)
    } else {
        write_journal(journal_path.as_deref(), None);
        if unsafe { IsIconic(hwnd_of(target)) }.as_bool() {
            unsafe {
                let _ = ShowWindow(hwnd_of(target), SW_RESTORE);
            }
        }
        let work = crate::switcher::monitor_at_cursor()
            .or_else(crate::switcher::monitor_primary)
            .map(|m| m.work)
            .unwrap_or_else(|| Rect::new(0, 0, 1920, 1080));
        let r = floating_rect(work);
        unsafe {
            let _ = SetWindowPos(
                hwnd_of(target),
                Some(HWND_TOPMOST),
                r.left,
                r.top,
                r.width(),
                r.height(),
                SWP_SHOWWINDOW,
            );
        }
        crate::window::bring_to_front(target);
        ToggleOutcome::Shown(title)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floating_rect_centers_proportionally_inside_work_area() {
        let work = Rect::new(0, 0, 2560, 1400);
        let r = floating_rect(work);
        assert!(r.left > 0 && r.right < 2560);
        assert!(r.top > 0 && r.bottom < 1400);
        assert!(((r.left + r.right) / 2 - 1280).abs() <= 1);
        assert!(((r.top + r.bottom) / 2 - 700).abs() <= 1);
    }
}
