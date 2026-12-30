//! 4-Corner macOS-style Hot Corners state machine and Win32 helpers (`rf-win`).
//!
//! Tracks pointer dwell inside the 4 corners of every connected monitor with hysteresis so a corner
//! fires once after `dwell_ms` and never re-fires until the pointer genuinely exits the corner
//! margin (`EXIT_MARGIN_PX`). Automatically suppresses firing while dragging, during full-screen
//! games, or while the display/session sleep gate is active.

use std::time::{Duration, Instant};

use crate::dock::layout::Rect;

/// Hot-zone square size in physical pixels at 100% DPI (scaled per monitor).
const ZONE_BASE_PX: f32 = 8.0;
/// Exit hysteresis radius in physical pixels at 100% DPI before a corner can re-arm.
const EXIT_BASE_PX: f32 = 28.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ScreenCorner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MonitorCornerBox {
    pub mon_id: isize,
    pub rect: Rect,
    pub scale: f32,
}

/// Pure dwell + hysteresis tracker for 4-corner Hot Corners.
#[derive(Default)]
pub struct HotCornerTracker {
    dwelling: Option<(isize, ScreenCorner, Instant)>,
    fired: Option<(isize, ScreenCorner)>,
}

impl HotCornerTracker {
    pub fn reset(&mut self) {
        self.dwelling = None;
        self.fired = None;
    }

    /// Evaluates pointer `(px, py)` against all `monitors` at timestamp `now`.
    /// Returns `Some(corner)` exactly once when the pointer has dwelled for `dwell`.
    pub fn poll(
        &mut self,
        px: i32,
        py: i32,
        monitors: &[MonitorCornerBox],
        dwell: Duration,
        suppressed: bool,
        now: Instant,
    ) -> Option<ScreenCorner> {
        if suppressed {
            self.dwelling = None;
            return None;
        }

        // If a corner already fired, stay disarmed until the pointer leaves its wider exit margin.
        if let Some((fmon, fcorner)) = self.fired {
            let still_near = monitors
                .iter()
                .find(|m| m.mon_id == fmon)
                .is_some_and(|m| in_corner(px, py, m.rect, fcorner, (EXIT_BASE_PX * m.scale).round() as i32));
            if still_near {
                self.dwelling = None;
                return None;
            }
            self.fired = None;
        }

        let hit = find_hit(px, py, monitors);
        match (hit, self.dwelling) {
            (None, _) => {
                self.dwelling = None;
                None
            }
            (Some((mon, corner)), Some((dmon, dcorner, since))) if mon == dmon && corner == dcorner => {
                if now.saturating_duration_since(since) >= dwell {
                    self.dwelling = None;
                    self.fired = Some((mon, corner));
                    Some(corner)
                } else {
                    None
                }
            }
            (Some((mon, corner)), _) => {
                self.dwelling = Some((mon, corner, now));
                if dwell.is_zero() {
                    self.dwelling = None;
                    self.fired = Some((mon, corner));
                    Some(corner)
                } else {
                    None
                }
            }
        }
    }
}

/// Returns the `(monitor_id, corner)` currently under `(px, py)`, if any. Pure.
pub fn detect_corner(px: i32, py: i32, monitors: &[MonitorCornerBox]) -> Option<(isize, ScreenCorner)> {
    find_hit(px, py, monitors)
}

fn find_hit(px: i32, py: i32, monitors: &[MonitorCornerBox]) -> Option<(isize, ScreenCorner)> {
    for m in monitors {
        if !m.rect.contains(px, py) {
            continue;
        }
        let z = (ZONE_BASE_PX * m.scale.max(1.0)).round().max(4.0) as i32;
        for c in [
            ScreenCorner::TopLeft,
            ScreenCorner::TopRight,
            ScreenCorner::BottomLeft,
            ScreenCorner::BottomRight,
        ] {
            if in_corner(px, py, m.rect, c, z) {
                return Some((m.mon_id, c));
            }
        }
    }
    None
}

fn in_corner(px: i32, py: i32, r: Rect, corner: ScreenCorner, size: i32) -> bool {
    let s = size.max(1);
    match corner {
        ScreenCorner::TopLeft => px >= r.left && px < r.left + s && py >= r.top && py < r.top + s,
        ScreenCorner::TopRight => px >= r.right - s && px < r.right && py >= r.top && py < r.top + s,
        ScreenCorner::BottomLeft => px >= r.left && px < r.left + s && py >= r.bottom - s && py < r.bottom,
        ScreenCorner::BottomRight => px >= r.right - s && px < r.right && py >= r.bottom - s && py < r.bottom,
    }
}

/// Returns current connected monitors as [`MonitorCornerBox`] entries.
pub fn current_monitors() -> Vec<MonitorCornerBox> {
    crate::dock::monitors::displays()
        .into_iter()
        .map(|d| MonitorCornerBox {
            mon_id: d.info.handle,
            rect: d.info.rect,
            scale: d.info.scale().max(1.0),
        })
        .collect()
}

/// Locks the Windows session (`Win+L` equivalent).
pub fn lock_workstation() {
    use windows::Win32::System::Shutdown::LockWorkStation;
    let _ = unsafe { LockWorkStation() };
}

/// Powers off displays cleanly (`SC_MONITORPOWER = 2`).
pub fn sleep_displays() {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, PostMessageW, SC_MONITORPOWER, WM_SYSCOMMAND};
    let _ = unsafe { PostMessageW(Some(HWND_BROADCAST), WM_SYSCOMMAND, WPARAM(SC_MONITORPOWER as usize), LPARAM(2)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon() -> Vec<MonitorCornerBox> {
        vec![MonitorCornerBox {
            mon_id: 1,
            rect: Rect::new(0, 0, 2560, 1440),
            scale: 1.0,
        }]
    }

    #[test]
    fn fires_after_dwell_and_requires_exit_margin_to_rearm() {
        let mut tr = HotCornerTracker::default();
        let ms = mon();
        let dwell = Duration::from_millis(250);
        let t0 = Instant::now();

        assert_eq!(tr.poll(2, 2, &ms, dwell, false, t0), None);
        assert_eq!(tr.poll(3, 3, &ms, dwell, false, t0 + Duration::from_millis(200)), None);
        assert_eq!(tr.poll(2, 2, &ms, dwell, false, t0 + Duration::from_millis(260)), Some(ScreenCorner::TopLeft));

        // Staying inside exit margin never re-fires.
        assert_eq!(tr.poll(15, 15, &ms, dwell, false, t0 + Duration::from_millis(900)), None);
        assert_eq!(tr.poll(2, 2, &ms, dwell, false, t0 + Duration::from_millis(1500)), None);

        // Moving cleanly outside margin re-arms the corner.
        assert_eq!(tr.poll(100, 100, &ms, dwell, false, t0 + Duration::from_millis(1600)), None);
        assert_eq!(tr.poll(1, 1, &ms, dwell, false, t0 + Duration::from_millis(1700)), None);
        assert_eq!(tr.poll(1, 1, &ms, dwell, false, t0 + Duration::from_millis(2000)), Some(ScreenCorner::TopLeft));
    }

    #[test]
    fn suppressed_during_fullscreen_or_drag_and_detects_all_four_corners() {
        let mut tr = HotCornerTracker::default();
        let ms = mon();
        let t0 = Instant::now();
        assert_eq!(tr.poll(2558, 2, &ms, Duration::ZERO, true, t0), None);
        assert_eq!(tr.poll(2558, 2, &ms, Duration::ZERO, false, t0), Some(ScreenCorner::TopRight));
        assert_eq!(tr.poll(100, 100, &ms, Duration::ZERO, false, t0), None);
        assert_eq!(tr.poll(2, 1438, &ms, Duration::ZERO, false, t0), Some(ScreenCorner::BottomLeft));
        assert_eq!(tr.poll(100, 100, &ms, Duration::ZERO, false, t0), None);
        assert_eq!(tr.poll(2558, 1438, &ms, Duration::ZERO, false, t0), Some(ScreenCorner::BottomRight));
    }
}
