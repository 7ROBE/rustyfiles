//! Win32 Aero Snap window placement (`Win+Left/Right/Up/Down`, `Win+Shift+Left/Right`) for
//! Shell mode when Explorer is not running. Always invoke off the UI thread.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use rf_core::winsnap::{SnapAction, SnapCommand, WindowSnapshot, WindowState, WorkRect, adjust_for_frame, decide, order_monitors};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    MONITOR_DEFAULTTONEAREST, MonitorFromWindow, RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE,
    RedrawWindow,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOZORDER, SetWindowPos, ShowWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_THICKFRAME,
};

static REMEMBERED: OnceLock<Mutex<HashMap<isize, WorkRect>>> = OnceLock::new();

fn remembered_map() -> &'static Mutex<HashMap<isize, WorkRect>> {
    REMEMBERED.get_or_init(|| Mutex::new(HashMap::new()))
}

fn is_shell_or_desktop_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
    )
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) }.max(0) as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn rect_of(r: RECT) -> WorkRect {
    WorkRect::new(r.left, r.top, r.right, r.bottom)
}

fn visible_bounds(hwnd: HWND) -> Option<(WorkRect, WorkRect)> {
    let mut outer = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut outer).ok()? };
    let mut frame = outer;
    let _ = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    Some((rect_of(outer), rect_of(frame)))
}

fn monitor_work_areas() -> Vec<WorkRect> {
    let list = crate::desktop::monitors::list();
    let raw: Vec<WorkRect> = list.into_iter().map(|m| WorkRect::new(m.work.left, m.work.top, m.work.right, m.work.bottom)).collect();
    order_monitors(&raw).into_iter().map(|(_, r)| r).collect()
}

fn monitor_index_for(hwnd: HWND, monitors: &[WorkRect], fallback_rect: WorkRect) -> usize {
    if monitors.is_empty() {
        return 0;
    }
    let hmon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut mi = windows::Win32::Graphics::Gdi::MONITORINFO {
        cbSize: std::mem::size_of::<windows::Win32::Graphics::Gdi::MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { windows::Win32::Graphics::Gdi::GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        let target = rect_of(mi.rcWork);
        if let Some(ix) = monitors.iter().position(|m| m.approx_eq(target, 4)) {
            return ix;
        }
    }
    // Fallback: pick monitor whose center is closest to the window center.
    let cx = (fallback_rect.left + fallback_rect.right) / 2;
    let cy = (fallback_rect.top + fallback_rect.bottom) / 2;
    monitors
        .iter()
        .enumerate()
        .min_by_key(|(_, m)| {
            let mx = (m.left + m.right) / 2;
            let my = (m.top + m.bottom) / 2;
            (cx - mx).abs() + (cy - my).abs()
        })
        .map_or(0, |(i, _)| i)
}

fn place_visible(hwnd: HWND, target: WorkRect, restore_first: bool) -> bool {
    if restore_first {
        crate::tiling::restore_and_wait_unmaximized(hwnd);
    }
    if unsafe { IsZoomed(hwnd) }.as_bool() || unsafe { IsIconic(hwnd) }.as_bool() {
        return false;
    }
    let adjusted = match visible_bounds(hwnd) {
        Some((outer, frame)) => adjust_for_frame(target, outer, frame),
        None => target,
    };
    let ok = unsafe {
        SetWindowPos(
            hwnd,
            None,
            adjusted.left,
            adjusted.top,
            adjusted.width().max(1),
            adjusted.height().max(1),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOCOPYBITS,
        )
        .is_ok()
    };
    if ok {
        unsafe {
            let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
        }
        crate::tiling::schedule_chromium_frame_settle(hwnd.0 as isize);
    }
    ok
}

/// Applies `cmd` to the current foreground window. Returns `true` when a window action ran.
pub fn apply(cmd: SnapCommand) -> bool {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
        return false;
    }
    let raw = hwnd.0 as isize;
    // Never snap desktop cover windows or system shell chrome.
    if crate::desktop::cover::is_cover(raw) || crate::desktop::cover::is_marked_cover(raw) {
        return false;
    }
    let class = window_class(hwnd);
    if is_shell_or_desktop_class(&class) {
        return false;
    }
    let ex = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    let Some((_, frame)) = visible_bounds(hwnd) else {
        return false;
    };
    let monitors = monitor_work_areas();
    if monitors.is_empty() {
        return false;
    }
    let state = if unsafe { IsIconic(hwnd) }.as_bool() {
        WindowState::Minimized
    } else if unsafe { IsZoomed(hwnd) }.as_bool() {
        WindowState::Maximized
    } else {
        WindowState::Normal
    };
    let snapshot = WindowSnapshot {
        rect: frame,
        state,
        monitor_index: monitor_index_for(hwnd, &monitors, frame),
        can_resize: style & WS_THICKFRAME.0 != 0,
        can_maximize: style & WS_MAXIMIZEBOX.0 != 0,
        can_minimize: style & WS_MINIMIZEBOX.0 != 0,
    };

    let remembered = remembered_map().lock().unwrap_or_else(|e| e.into_inner()).get(&raw).copied();
    let action = decide(snapshot, &monitors, remembered, cmd);

    match action {
        SnapAction::None => false,
        SnapAction::Maximize => {
            let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            crate::tiling::schedule_chromium_frame_settle(raw);
            true
        }
        SnapAction::Restore => {
            let _ = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            crate::tiling::schedule_chromium_frame_settle(raw);
            true
        }
        SnapAction::Minimize => {
            let _ = unsafe { ShowWindow(hwnd, SW_MINIMIZE) };
            true
        }
        SnapAction::Place { rect, restore_first, remember_current, clear_remembered } => {
            if remember_current {
                let mut guard = remembered_map().lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= 128 {
                    guard.retain(|&h, _| unsafe { IsWindow(Some(HWND(h as *mut _))) }.as_bool());
                }
                guard.entry(raw).or_insert(frame);
            } else if clear_remembered {
                remembered_map().lock().unwrap_or_else(|e| e.into_inner()).remove(&raw);
            }
            place_visible(hwnd, rect, restore_first)
        }
        SnapAction::MoveMaximized { target_work } => {
            crate::tiling::restore_and_wait_unmaximized(hwnd);
            let target = WorkRect::new(
                target_work.left + 40,
                target_work.top + 40,
                (target_work.left + 40 + (target_work.width() * 3 / 4).max(320)).min(target_work.right),
                (target_work.top + 40 + (target_work.height() * 3 / 4).max(240)).min(target_work.bottom),
            );
            let moved = place_visible(hwnd, target, false);
            let _ = unsafe { ShowWindow(hwnd, SW_MAXIMIZE) };
            crate::tiling::schedule_chromium_frame_settle(raw);
            moved
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_and_desktop_classes_are_never_snapped() {
        for cls in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            assert!(is_shell_or_desktop_class(cls));
        }
        assert!(!is_shell_or_desktop_class("Zed::Window"));
        assert!(!is_shell_or_desktop_class("Chrome_WidgetWin_1"));
    }
}
