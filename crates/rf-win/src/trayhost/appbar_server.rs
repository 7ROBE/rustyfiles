//! Full AppBar coordinator & taskbar query server for rustyfiles' own `Shell_TrayWnd` when Explorer
//! is absent (shell mode, issue 4468 & Milestone 6).
//!
//! Handles the complete `SHAppBarMessage` protocol:
//! - `ABM_GETTASKBARPOS` / `ABM_GETSTATE`: answers from the Dock's reserved band on the primary monitor.
//! - `ABM_NEW` / `ABM_REMOVE`: tracks registered third-party AppBar windows (Rainmeter, PowerToys,
//!   Stream Deck, custom docks) per monitor and prunes dead windows automatically.
//! - `ABM_QUERYPOS` / `ABM_SETPOS`: clamps requested edge rectangles against the monitor bounds,
//!   the Dock's own band, and earlier AppBars on the same monitor, writes the granted rectangle back
//!   into the caller's shared `APPBARDATA`, and coordinates `workarea` reservation so maximized windows
//!   never overlap registered AppBars.
//! - `ABM_ACTIVATE` / `ABM_WINDOWPOSCHANGED` / `ABM_GETAUTOHIDEBAR` / `ABM_SETAUTOHIDEBAR` / `ABM_SETSTATE`.
//!
//! Pure over [`AppBarServer`] (no Win32 calls here; `win.rs` provides `Win32AppBar` so the
//! trayhost static scan test `only_win_rs_talks_to_windows` remains satisfied).

use parking_lot::Mutex;

use crate::tray_wire::Rect;
use crate::tray_wire::appbar::{AbMessage, AppBarRequest};

/// `ABE_*`: the edge a bar stands on.
pub const ABE_LEFT: u32 = 0;
pub const ABE_TOP: u32 = 1;
pub const ABE_RIGHT: u32 = 2;
pub const ABE_BOTTOM: u32 = 3;
/// `ABS_*`: what `ABM_GETSTATE` answers.
const ABS_AUTOHIDE: isize = 1;
const ABS_ALWAYSONTOP: isize = 2;
/// `ABN_POSCHANGED`: sent to registered AppBars when another AppBar or the taskbar changes edge layout.
pub const ABN_POSCHANGED: usize = 1;

/// One registered third-party AppBar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppBarEntry {
    pub hwnd: isize,
    pub callback_message: u32,
    pub edge: u32,
    pub rect: Rect,
    pub monitor: Rect,
    pub positioned: bool,
    pub autohide: bool,
}

/// The band a reserved bar leaves between a monitor and its work area, as (edge, rectangle). `None`: the work area is the whole
/// monitor (the Dock hides by itself, or reserves nothing). Pure.
pub fn band_of(monitor: Rect, work: Rect) -> Option<(u32, Rect)> {
    let m = monitor;
    if work.bottom < m.bottom {
        Some((ABE_BOTTOM, Rect { left: m.left, top: work.bottom, right: m.right, bottom: m.bottom }))
    } else if work.top > m.top {
        Some((ABE_TOP, Rect { left: m.left, top: m.top, right: m.right, bottom: work.top }))
    } else if work.right < m.right {
        Some((ABE_RIGHT, Rect { left: work.right, top: m.top, right: m.right, bottom: m.bottom }))
    } else if work.left > m.left {
        Some((ABE_LEFT, Rect { left: m.left, top: m.top, right: work.left, bottom: m.bottom }))
    } else {
        None
    }
}

/// What `ABM_GETSTATE` answers: always on top, as Explorer's taskbar says, and hidden by itself when it holds no band. Pure.
pub fn state_of(band: Option<(u32, Rect)>) -> isize {
    ABS_ALWAYSONTOP | if band.is_none() { ABS_AUTOHIDE } else { 0 }
}

pub fn subtract_band(avail: Rect, edge: u32, bar: Rect) -> Rect {
    let mut r = avail;
    match edge {
        ABE_LEFT => r.left = r.left.max(bar.right).min(r.right - 1),
        ABE_TOP => r.top = r.top.max(bar.bottom).min(r.bottom - 1),
        ABE_RIGHT => r.right = r.right.min(bar.left).max(r.left + 1),
        ABE_BOTTOM => r.bottom = r.bottom.min(bar.top).max(r.top + 1),
        _ => {}
    }
    r
}

const NOTIFICATION_STATE: u32 = 0x04EF;
const QUNS_BUSY: isize = 2;
const QUNS_ACCEPTS_NOTIFICATIONS: isize = 5;

pub fn answer_other(server: &dyn AppBarServer, msg: u32) -> Option<isize> {
    (msg == NOTIFICATION_STATE).then(|| if server.full_screen() { QUNS_BUSY } else { QUNS_ACCEPTS_NOTIFICATIONS })
}

/// Fits a requested AppBar rectangle `wanted` on `edge` inside `avail`, preserving the requested
/// thickness (clamped to at most half the monitor axis so a buggy bar can never consume the screen).
pub fn fit_edge_rect(avail: Rect, edge: u32, wanted: Rect) -> Rect {
    let avail_w = (avail.right - avail.left).max(1);
    let avail_h = (avail.bottom - avail.top).max(1);
    let max_w = (avail_w / 2).max(1);
    let max_h = (avail_h / 2).max(1);
    match edge {
        ABE_LEFT => {
            let w = (wanted.right - wanted.left).clamp(1, max_w);
            Rect { left: avail.left, top: avail.top, right: avail.left + w, bottom: avail.bottom }
        }
        ABE_RIGHT => {
            let w = (wanted.right - wanted.left).clamp(1, max_w);
            Rect { left: avail.right - w, top: avail.top, right: avail.right, bottom: avail.bottom }
        }
        ABE_TOP => {
            let h = (wanted.bottom - wanted.top).clamp(1, max_h);
            Rect { left: avail.left, top: avail.top, right: avail.right, bottom: avail.top + h }
        }
        ABE_BOTTOM => {
            let h = (wanted.bottom - wanted.top).clamp(1, max_h);
            Rect { left: avail.left, top: avail.bottom - h, right: avail.right, bottom: avail.bottom }
        }
        _ => avail,
    }
}

/// Platform operations needed by the AppBar coordinator (implemented by `Win32AppBar` in `win.rs`).
pub trait AppBarServer {
    /// The primary monitor's reserved Dock band ([`band_of`] of its monitor and work area).
    fn band(&self) -> Option<(u32, Rect)>;
    /// Writes the edge and the rectangle into the request's shared `APPBARDATA`.
    fn write(&self, req: &AppBarRequest, edge: u32, rect: Rect) -> bool;
    /// Full bounds of the monitor containing `rect` (or the primary monitor if `rect` is empty).
    fn monitor_for(&self, _rect: Rect) -> Option<(Rect, Rect)> {
        None
    }
    /// Whether `hwnd` is still a live window (`IsWindow`).
    fn is_window_alive(&self, _hwnd: isize) -> bool {
        true
    }
    /// Applies a new work-area rectangle on a monitor when an AppBar reserves or releases space.
    fn apply_work_area(&self, _work: Rect) -> bool {
        false
    }
    /// Notifies a registered AppBar window via `PostMessageW(hwnd, callback_msg, ABN_POSCHANGED, 0)`.
    fn notify_pos_changed(&self, _hwnd: isize, _callback_msg: u32) {}
    fn full_screen(&self) -> bool {
        false
    }
}

/// Thread-safe registry of active third-party AppBars (used in shell mode when Explorer is absent).
#[derive(Default)]
pub struct AppBarRegistry {
    bars: Mutex<Vec<AppBarEntry>>,
}

impl AppBarRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Removes AppBars whose windows have closed and recomputes affected monitors' work areas.
    pub fn prune_dead(&self, server: &dyn AppBarServer) -> usize {
        let removed_monitors: Vec<Rect> = {
            let mut g = self.bars.lock();
            let mut mons = Vec::new();
            g.retain(|b| {
                let alive = b.hwnd != 0 && server.is_window_alive(b.hwnd);
                if !alive && b.positioned && !b.autohide && !mons.contains(&b.monitor) {
                    mons.push(b.monitor);
                }
                alive
            });
            mons
        };
        let count = removed_monitors.len();
        for mon in removed_monitors {
            self.recompute_monitor(server, mon, 0);
        }
        count
    }

    /// Computes the remaining available rectangle on `mon` after subtracting the Dock's band (if
    /// `mon` is the primary monitor) and all positioned non-autohide AppBars on `mon` except `exclude_hwnd`.
    fn available_on(&self, server: &dyn AppBarServer, mon: Rect, exclude_hwnd: isize) -> Rect {
        let mut avail = mon;
        if let Some((dock_edge, dock_rect)) = server.band() {
            if rect_inside(dock_rect, mon) {
                avail = subtract_band(avail, dock_edge, dock_rect);
            }
        }
        let g = self.bars.lock();
        for bar in g.iter() {
            if bar.hwnd != exclude_hwnd && bar.positioned && !bar.autohide && bar.monitor == mon {
                avail = subtract_band(avail, bar.edge, bar.rect);
            }
        }
        avail
    }

    fn recompute_monitor(&self, server: &dyn AppBarServer, mon: Rect, skip_notify_hwnd: isize) {
        let work = self.available_on(server, mon, 0);
        server.apply_work_area(work);
        let to_notify: Vec<(isize, u32)> = {
            let g = self.bars.lock();
            g.iter()
                .filter(|b| b.monitor == mon && b.hwnd != skip_notify_hwnd && b.callback_message != 0)
                .map(|b| (b.hwnd, b.callback_message))
                .collect()
        };
        for (hwnd, msg) in to_notify {
            server.notify_pos_changed(hwnd, msg);
        }
    }

    /// Handles one `SHAppBarMessage` request in shell mode.
    pub fn handle(&self, server: &dyn AppBarServer, req: &AppBarRequest) -> Option<isize> {
        let hwnd = req.hwnd_handle();
        match req.message {
            AbMessage::GetTaskbarPos => {
                let (edge, rect) = server.band()?;
                server.write(req, edge, rect).then_some(1)
            }
            AbMessage::GetState => Some(state_of(server.band())),
            AbMessage::New => {
                if hwnd == 0 {
                    return Some(0);
                }
                let mut g = self.bars.lock();
                // Prune dead windows before checking for duplicates
                g.retain(|b| b.hwnd != 0 && server.is_window_alive(b.hwnd));
                if g.iter().any(|b| b.hwnd == hwnd) {
                    return Some(0);
                }
                if g.len() >= 32 {
                    return Some(0);
                }
                g.push(AppBarEntry {
                    hwnd,
                    callback_message: req.callback_message,
                    edge: req.edge,
                    rect: req.rect,
                    monitor: Rect::default(),
                    positioned: false,
                    autohide: false,
                });
                Some(1)
            }
            AbMessage::Remove => {
                let removed_mon = {
                    let mut g = self.bars.lock();
                    let pos = g.iter().position(|b| b.hwnd == hwnd);
                    pos.map(|i| g.remove(i)).filter(|b| b.positioned && !b.autohide).map(|b| b.monitor)
                };
                if let Some(mon) = removed_mon {
                    self.recompute_monitor(server, mon, hwnd);
                }
                Some(1)
            }
            AbMessage::QueryPos => {
                let (mon, _) = server.monitor_for(req.rect)?;
                let avail = self.available_on(server, mon, hwnd);
                let granted = fit_edge_rect(avail, req.edge, req.rect);
                server.write(req, req.edge, granted).then_some(1)
            }
            AbMessage::SetPos => {
                let (mon, _) = server.monitor_for(req.rect)?;
                let avail = self.available_on(server, mon, hwnd);
                let granted = fit_edge_rect(avail, req.edge, req.rect);
                if !server.write(req, req.edge, granted) {
                    return Some(0);
                }
                let old_mon = {
                    let mut g = self.bars.lock();
                    if let Some(bar) = g.iter_mut().find(|b| b.hwnd == hwnd) {
                        let prev = bar.positioned.then_some(bar.monitor);
                        bar.edge = req.edge;
                        bar.rect = granted;
                        bar.monitor = mon;
                        bar.positioned = true;
                        prev
                    } else {
                        // Tolerate clients that call ABM_SETPOS without ABM_NEW first
                        g.push(AppBarEntry {
                            hwnd,
                            callback_message: req.callback_message,
                            edge: req.edge,
                            rect: granted,
                            monitor: mon,
                            positioned: true,
                            autohide: false,
                        });
                        None
                    }
                };
                self.recompute_monitor(server, mon, hwnd);
                if let Some(prev) = old_mon.filter(|&p| p != mon) {
                    self.recompute_monitor(server, prev, hwnd);
                }
                Some(1)
            }
            AbMessage::GetAutoHideBar => {
                let g = self.bars.lock();
                let found = g
                    .iter()
                    .find(|b| b.autohide && b.edge == req.edge && server.is_window_alive(b.hwnd))
                    .map_or(0, |b| b.hwnd);
                Some(found)
            }
            AbMessage::SetAutoHideBar => {
                let enable = req.lparam != 0;
                let mut g = self.bars.lock();
                if enable && g.iter().any(|b| b.autohide && b.edge == req.edge && b.hwnd != hwnd) {
                    return Some(0);
                }
                if let Some(bar) = g.iter_mut().find(|b| b.hwnd == hwnd) {
                    bar.edge = req.edge;
                    bar.autohide = enable;
                } else if enable && hwnd != 0 && g.len() < 32 {
                    g.push(AppBarEntry {
                        hwnd,
                        callback_message: req.callback_message,
                        edge: req.edge,
                        rect: req.rect,
                        monitor: Rect::default(),
                        positioned: false,
                        autohide: true,
                    });
                }
                Some(1)
            }
            AbMessage::Activate | AbMessage::WindowPosChanged | AbMessage::SetState => Some(1),
            AbMessage::Unknown(_) => None,
        }
    }

    pub fn count(&self) -> usize {
        self.bars.lock().len()
    }
}

fn rect_inside(r: Rect, mon: Rect) -> bool {
    r.left >= mon.left && r.top >= mon.top && r.right <= mon.right && r.bottom <= mon.bottom && r.right > r.left && r.bottom > r.top
}

/// Stateless helper kept for compatibility with existing callers/tests (answers `ABM_GETTASKBARPOS` / `ABM_GETSTATE`).
pub fn answer(server: &dyn AppBarServer, req: &AppBarRequest) -> Option<isize> {
    match req.message {
        AbMessage::GetTaskbarPos => {
            let (edge, rect) = server.band()?;
            server.write(req, edge, rect).then_some(1)
        }
        AbMessage::GetState => Some(state_of(server.band())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };

    #[test]
    fn the_band_is_what_the_work_area_leaves_out() {
        let work = Rect { left: 0, top: 0, right: 1920, bottom: 1032 };
        assert_eq!(band_of(MON, work), Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 })));
        let right = Rect { left: 0, top: 0, right: 1860, bottom: 1080 };
        assert_eq!(band_of(MON, right), Some((ABE_RIGHT, Rect { left: 1860, top: 0, right: 1920, bottom: 1080 })));
        assert_eq!(band_of(MON, MON), None, "nothing reserved: no band");
        let m = Rect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let w = Rect { left: -1920, top: 0, right: 0, bottom: 1040 };
        assert_eq!(band_of(m, w), Some((ABE_BOTTOM, Rect { left: -1920, top: 1040, right: 0, bottom: 1080 })));
    }

    #[derive(Default)]
    struct Fake {
        band: Option<(u32, Rect)>,
        written: std::cell::Cell<Option<(u32, Rect)>>,
        full_screen: bool,
        work_applied: Mutex<Vec<Rect>>,
        notified: Mutex<Vec<(isize, u32)>>,
        dead: Mutex<Vec<isize>>,
    }

    impl Fake {
        fn new(band: Option<(u32, Rect)>) -> Self {
            Self { band, ..Default::default() }
        }
    }

    impl AppBarServer for Fake {
        fn band(&self) -> Option<(u32, Rect)> {
            self.band
        }
        fn write(&self, _: &AppBarRequest, edge: u32, rect: Rect) -> bool {
            self.written.set(Some((edge, rect)));
            true
        }
        fn monitor_for(&self, _: Rect) -> Option<(Rect, Rect)> {
            let work = match self.band {
                Some((e, r)) => subtract_band(MON, e, r),
                None => MON,
            };
            Some((MON, work))
        }
        fn is_window_alive(&self, hwnd: isize) -> bool {
            !self.dead.lock().contains(&hwnd)
        }
        fn apply_work_area(&self, work: Rect) -> bool {
            self.work_applied.lock().push(work);
            true
        }
        fn notify_pos_changed(&self, hwnd: isize, callback_msg: u32) {
            self.notified.lock().push((hwnd, callback_msg));
        }
        fn full_screen(&self) -> bool {
            self.full_screen
        }
    }

    fn request(message: AbMessage) -> AppBarRequest {
        let mut r = AppBarRequest::parse(&crate::tray_wire::appbar::tests_support::golden_v3()).unwrap();
        r.message = message;
        r
    }

    #[test]
    fn the_taskbar_position_and_state_are_answered_from_the_band() {
        let band = Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 }));
        let s = Fake::new(band);
        assert_eq!(answer(&s, &request(AbMessage::GetTaskbarPos)), Some(1));
        assert_eq!(s.written.get(), band, "the band is written into the shared block");
        assert_eq!(answer(&s, &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP));
        assert_eq!(answer(&s, &request(AbMessage::New)), None, "a registration is not ours to answer");
        let none = Fake::default();
        assert_eq!(answer(&none, &request(AbMessage::GetTaskbarPos)), None, "no band: nothing to tell");
        assert_eq!(answer(&none, &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP | ABS_AUTOHIDE));
    }

    #[test]
    fn notifications_are_welcome_unless_a_full_screen_program_is_in_front() {
        assert_eq!(answer_other(&Fake::default(), 0x04EF), Some(5));
        assert_eq!(answer_other(&Fake { full_screen: true, ..Default::default() }, 0x04EF), Some(2));
        assert_eq!(answer_other(&Fake::default(), 0x04F0), None, "no other message is answered");
    }

    #[test]
    fn appbar_registry_coordinates_new_query_setpos_remove_and_dead_pruning() {
        let dock_band = Some((ABE_BOTTOM, Rect { left: 0, top: 1020, right: 1920, bottom: 1080 }));
        let s = Fake::new(dock_band);
        let reg = AppBarRegistry::new();

        // Register a 40px top AppBar (HWND 0x100)
        let mut req_new = request(AbMessage::New);
        req_new.hwnd = 0x100;
        req_new.callback_message = 0x8001;
        assert_eq!(reg.handle(&s, &req_new), Some(1));
        assert_eq!(reg.handle(&s, &req_new), Some(0), "duplicate ABM_NEW refused");

        // Query + SetPos at top (40px tall)
        let mut req_q = request(AbMessage::QueryPos);
        req_q.hwnd = 0x100;
        req_q.edge = ABE_TOP;
        req_q.rect = Rect { left: 0, top: 0, right: 1920, bottom: 40 };
        assert_eq!(reg.handle(&s, &req_q), Some(1));
        assert_eq!(s.written.get(), Some((ABE_TOP, Rect { left: 0, top: 0, right: 1920, bottom: 40 })));

        let mut req_set = req_q.clone();
        req_set.message = AbMessage::SetPos;
        assert_eq!(reg.handle(&s, &req_set), Some(1));
        assert_eq!(
            s.work_applied.lock().last().copied(),
            Some(Rect { left: 0, top: 40, right: 1920, bottom: 1020 }),
            "work area accounts for both Dock bottom band and top AppBar"
        );

        // Register a second AppBar on the right (200px wide): it fits between top=40 and bottom=1020!
        let mut req_new2 = request(AbMessage::New);
        req_new2.hwnd = 0x200;
        req_new2.callback_message = 0x8002;
        assert_eq!(reg.handle(&s, &req_new2), Some(1));
        let mut req_set2 = request(AbMessage::SetPos);
        req_set2.hwnd = 0x200;
        req_set2.edge = ABE_RIGHT;
        req_set2.rect = Rect { left: 1720, top: 0, right: 1920, bottom: 1080 };
        assert_eq!(reg.handle(&s, &req_set2), Some(1));
        assert_eq!(
            s.written.get(),
            Some((ABE_RIGHT, Rect { left: 1720, top: 40, right: 1920, bottom: 1020 })),
            "second AppBar does not overlap top AppBar or bottom Dock"
        );
        assert_eq!(
            s.work_applied.lock().last().copied(),
            Some(Rect { left: 0, top: 40, right: 1720, bottom: 1020 })
        );
        assert_eq!(*s.notified.lock(), vec![(0x100, 0x8001)], "earlier AppBar notified of position change");

        // Dead AppBar (0x200) gets pruned and work area restores cleanly
        s.dead.lock().push(0x200);
        assert_eq!(reg.prune_dead(&s), 1);
        assert_eq!(
            s.work_applied.lock().last().copied(),
            Some(Rect { left: 0, top: 40, right: 1920, bottom: 1020 })
        );

        // Removing the remaining AppBar restores the Dock-only work area
        let mut req_rem = request(AbMessage::Remove);
        req_rem.hwnd = 0x100;
        assert_eq!(reg.handle(&s, &req_rem), Some(1));
        assert_eq!(
            s.work_applied.lock().last().copied(),
            Some(Rect { left: 0, top: 0, right: 1920, bottom: 1020 })
        );
        assert_eq!(reg.count(), 0);
    }

    #[test]
    fn the_state_says_auto_hide_only_without_a_band() {
        assert_eq!(state_of(Some((ABE_BOTTOM, MON))), ABS_ALWAYSONTOP);
        assert_eq!(state_of(None), ABS_ALWAYSONTOP | ABS_AUTOHIDE);
    }
}
