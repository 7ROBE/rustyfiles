//! Always-On-Top window pinning (`Win+Ctrl+T`) and smooth window opacity control (`Win+Ctrl+Up/Down`).
//!
//! Pure Win32 helpers operating on the current foreground manageable window while refusing to pin
//! or dim shell/desktop/dock surfaces.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, GetWindowTextW, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow,
    LWA_ALPHA, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SetWindowPos, WS_EX_LAYERED, WS_EX_TOPMOST,
};

use crate::switcher::is_shell_window;

pub const MIN_OPACITY_PCT: u8 = 30;
pub const MAX_OPACITY_PCT: u8 = 100;
pub const OPACITY_STEP_PCT: i32 = 10;

struct OpacityEntry {
    pct: u8,
    added_layered: bool,
}

#[derive(Default)]
struct State {
    pinned: HashSet<isize>,
    opacity: HashMap<isize, OpacityEntry>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State::default()))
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

/// Pure helper computing clamped next opacity percentage.
pub fn step_pct(current: u8, delta: i32) -> u8 {
    (i32::from(current) + delta).clamp(i32::from(MIN_OPACITY_PCT), i32::from(MAX_OPACITY_PCT)) as u8
}

/// Pure helper converting percentage (`30..=100`) to Win32 `LWA_ALPHA` byte (`77..=255`).
pub fn pct_to_alpha(pct: u8) -> u8 {
    let clamped = pct.clamp(MIN_OPACITY_PCT, MAX_OPACITY_PCT);
    ((u32::from(clamped) * 255 + 50) / 100).min(255) as u8
}

/// Toggles Always-On-Top (`HWND_TOPMOST`) on the current foreground manageable window.
/// Returns `Some((hwnd, title, now_pinned))`.
pub fn toggle_topmost_foreground() -> Option<(isize, String, bool)> {
    let fg = crate::dock::foreground_root();
    if fg == 0 || !is_alive(fg) || is_shell_window(fg) {
        return None;
    }
    let ex = unsafe { GetWindowLongPtrW(hwnd_of(fg), GWL_EXSTYLE) } as u32;
    let was_topmost = (ex & WS_EX_TOPMOST.0) != 0;
    let now_topmost = !was_topmost;
    let insert_after = if now_topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe {
        let _ = SetWindowPos(
            hwnd_of(fg),
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.pinned.retain(|&h| is_alive(h));
        if now_topmost {
            st.pinned.insert(fg);
        } else {
            st.pinned.remove(&fg);
        }
    }
    Some((fg, title_of(fg), now_topmost))
}

/// Adjusts the foreground manageable window's opacity by `delta_pct` (e.g. `+10` or `-10`).
/// Returns `Some((hwnd, title, new_pct))`.
pub fn step_opacity_foreground(delta_pct: i32) -> Option<(isize, String, u8)> {
    let fg = crate::dock::foreground_root();
    if fg == 0 || !is_alive(fg) || is_shell_window(fg) {
        return None;
    }
    let (next_pct, added_layered) = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.opacity.retain(|&h, _| is_alive(h));
        let cur = st.opacity.get(&fg).map_or(MAX_OPACITY_PCT, |e| e.pct);
        let next = step_pct(cur, delta_pct);
        let ex = unsafe { GetWindowLongPtrW(hwnd_of(fg), GWL_EXSTYLE) } as u32;
        let was_layered = (ex & WS_EX_LAYERED.0) != 0;
        let added = st.opacity.get(&fg).map_or(!was_layered, |e| e.added_layered);
        if next >= MAX_OPACITY_PCT {
            st.opacity.remove(&fg);
        } else {
            st.opacity.insert(fg, OpacityEntry { pct: next, added_layered: added });
        }
        (next, added)
    };

    let ex = unsafe { GetWindowLongPtrW(hwnd_of(fg), GWL_EXSTYLE) } as u32;
    if next_pct >= MAX_OPACITY_PCT {
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd_of(fg), COLORREF(0), 255, LWA_ALPHA);
            if added_layered && (ex & WS_EX_LAYERED.0) != 0 {
                let _ = SetWindowLongPtrW(hwnd_of(fg), GWL_EXSTYLE, (ex & !WS_EX_LAYERED.0) as isize);
            }
        }
    } else {
        unsafe {
            if (ex & WS_EX_LAYERED.0) == 0 {
                let _ = SetWindowLongPtrW(hwnd_of(fg), GWL_EXSTYLE, (ex | WS_EX_LAYERED.0) as isize);
            }
            let _ = SetLayeredWindowAttributes(hwnd_of(fg), COLORREF(0), pct_to_alpha(next_pct), LWA_ALPHA);
        }
    }
    Some((fg, title_of(fg), next_pct))
}

/// Returns whether `hwnd` was pinned Always-On-Top via RustyFiles.
pub fn is_pinned(hwnd: isize) -> bool {
    state().lock().unwrap_or_else(|e| e.into_inner()).pinned.contains(&hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_step_and_alpha_clamp_cleanly() {
        assert_eq!(step_pct(100, -10), 90);
        assert_eq!(step_pct(30, -10), 30);
        assert_eq!(step_pct(95, 10), 100);
        assert_eq!(pct_to_alpha(100), 255);
        assert_eq!(pct_to_alpha(50), 128);
        assert_eq!(pct_to_alpha(30), 77);
    }
}
