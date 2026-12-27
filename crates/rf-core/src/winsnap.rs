//! Pure Aero Snap window-placement state machine and geometry math (`Win+Left/Right/Up/Down`,
//! `Win+Shift+Left/Right`). Platform-independent so every state transition, quarter snap,
//! multi-monitor move, and DWM border adjustment is unit-tested without touching real windows.

/// Which window-snap shortcut was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapCommand {
    /// Win+Left: snap left half, unsnap from right, or step onto the monitor to the left.
    Left,
    /// Win+Right: snap right half, unsnap from left, or step onto the monitor to the right.
    Right,
    /// Win+Up: promote half to top quarter, expand bottom quarter to half, or maximize.
    Up,
    /// Win+Down: restore maximized, expand top quarter to half, demote half to bottom quarter, or minimize.
    Down,
    /// Win+Shift+Left: move the window onto the previous monitor (wrapping around).
    MoveMonitorLeft,
    /// Win+Shift+Right: move the window onto the next monitor (wrapping around).
    MoveMonitorRight,
}

/// Physical-pixel rectangle (monitor work area or window frame).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub fn approx_eq(self, other: Self, tol: i32) -> bool {
        (self.left - other.left).abs() <= tol
            && (self.top - other.top).abs() <= tol
            && (self.right - other.right).abs() <= tol
            && (self.bottom - other.bottom).abs() <= tol
    }
}

/// Standard half and quarter snap regions within one monitor's work area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapZone {
    LeftHalf,
    RightHalf,
    TopLeft,
    BottomLeft,
    TopRight,
    BottomRight,
}

impl SnapZone {
    pub const ALL: [SnapZone; 6] = [
        SnapZone::LeftHalf,
        SnapZone::RightHalf,
        SnapZone::TopLeft,
        SnapZone::BottomLeft,
        SnapZone::TopRight,
        SnapZone::BottomRight,
    ];

    /// Computes the exact pixel rectangle for this zone inside `work`.
    pub fn rect_in(self, work: WorkRect) -> WorkRect {
        let mid_x = work.left + work.width() / 2;
        let mid_y = work.top + work.height() / 2;
        match self {
            SnapZone::LeftHalf => WorkRect::new(work.left, work.top, mid_x, work.bottom),
            SnapZone::RightHalf => WorkRect::new(mid_x, work.top, work.right, work.bottom),
            SnapZone::TopLeft => WorkRect::new(work.left, work.top, mid_x, mid_y),
            SnapZone::BottomLeft => WorkRect::new(work.left, mid_y, mid_x, work.bottom),
            SnapZone::TopRight => WorkRect::new(mid_x, work.top, work.right, mid_y),
            SnapZone::BottomRight => WorkRect::new(mid_x, mid_y, work.right, work.bottom),
        }
    }
}

/// Current show state of the foreground window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowState {
    Normal,
    Maximized,
    Minimized,
}

/// Geometry and state snapshot of the foreground window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowSnapshot {
    /// Visible frame bounds (DWM extended frame when available, else outer window rect).
    pub rect: WorkRect,
    pub state: WindowState,
    /// Index into the sorted `monitors` slice.
    pub monitor_index: usize,
    pub can_resize: bool,
    pub can_maximize: bool,
    pub can_minimize: bool,
}

/// What the platform layer should perform on the foreground window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAction {
    /// No-op (e.g. single monitor on MoveMonitor, or window cannot perform the action).
    None,
    Maximize,
    Restore,
    Minimize,
    /// Place the visible window frame at `rect`.
    Place {
        rect: WorkRect,
        /// Un-maximize or un-minimize first so `SetWindowPos` takes effect cleanly.
        restore_first: bool,
        /// Save the window's current normal rect as its pre-snap restore rect if none is saved yet.
        remember_current: bool,
        /// Forget any saved pre-snap rect (the window is now floating/unsnapped again).
        clear_remembered: bool,
    },
    /// Move a maximized window onto another monitor's work area and re-maximize it there.
    MoveMaximized {
        target_work: WorkRect,
    },
}

/// Pixel tolerance used to recognize whether a window is currently snapped to a zone.
pub const ZONE_TOLERANCE: i32 = 24;

/// Detects which snap zone (if any) `rect` matches inside `work`.
pub fn detect_zone(rect: WorkRect, work: WorkRect) -> Option<SnapZone> {
    SnapZone::ALL.into_iter().find(|zone| rect.approx_eq(zone.rect_in(work), ZONE_TOLERANCE))
}

/// Sorts monitors left-to-right, breaking ties top-to-bottom, and returns `(sorted_rects, original_indices)`.
pub fn order_monitors(monitors: &[WorkRect]) -> Vec<(usize, WorkRect)> {
    let mut indexed: Vec<(usize, WorkRect)> = monitors.iter().copied().enumerate().collect();
    indexed.sort_by_key(|&(_, r)| (r.left, r.top, r.right, r.bottom));
    indexed
}

/// Decides the next [`SnapAction`] given the window snapshot, sorted monitor work areas,
/// any previously remembered floating rect before snapping, and the user's [`SnapCommand`].
pub fn decide(
    win: WindowSnapshot,
    monitors: &[WorkRect],
    remembered: Option<WorkRect>,
    cmd: SnapCommand,
) -> SnapAction {
    let Some(&work) = monitors.get(win.monitor_index) else {
        return SnapAction::None;
    };
    let zone = if win.state == WindowState::Normal { detect_zone(win.rect, work) } else { None };
    let restore_first = win.state != WindowState::Normal;

    match cmd {
        SnapCommand::Left => {
            if !win.can_resize {
                return SnapAction::None;
            }
            match zone {
                Some(SnapZone::LeftHalf | SnapZone::TopLeft | SnapZone::BottomLeft) => {
                    if win.monitor_index > 0 {
                        let prev = monitors[win.monitor_index - 1];
                        SnapAction::Place {
                            rect: SnapZone::RightHalf.rect_in(prev),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: false,
                        }
                    } else if let Some(saved) = remembered {
                        SnapAction::Place {
                            rect: clamp_into(saved, work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: true,
                        }
                    } else {
                        SnapAction::None
                    }
                }
                Some(SnapZone::RightHalf | SnapZone::TopRight | SnapZone::BottomRight) => {
                    if let Some(saved) = remembered {
                        SnapAction::Place {
                            rect: clamp_into(saved, work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: true,
                        }
                    } else {
                        SnapAction::Place {
                            rect: SnapZone::LeftHalf.rect_in(work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: false,
                        }
                    }
                }
                None => SnapAction::Place {
                    rect: SnapZone::LeftHalf.rect_in(work),
                    restore_first,
                    remember_current: win.state == WindowState::Normal,
                    clear_remembered: false,
                },
            }
        }
        SnapCommand::Right => {
            if !win.can_resize {
                return SnapAction::None;
            }
            match zone {
                Some(SnapZone::RightHalf | SnapZone::TopRight | SnapZone::BottomRight) => {
                    if win.monitor_index + 1 < monitors.len() {
                        let next = monitors[win.monitor_index + 1];
                        SnapAction::Place {
                            rect: SnapZone::LeftHalf.rect_in(next),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: false,
                        }
                    } else if let Some(saved) = remembered {
                        SnapAction::Place {
                            rect: clamp_into(saved, work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: true,
                        }
                    } else {
                        SnapAction::None
                    }
                }
                Some(SnapZone::LeftHalf | SnapZone::TopLeft | SnapZone::BottomLeft) => {
                    if let Some(saved) = remembered {
                        SnapAction::Place {
                            rect: clamp_into(saved, work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: true,
                        }
                    } else {
                        SnapAction::Place {
                            rect: SnapZone::RightHalf.rect_in(work),
                            restore_first: false,
                            remember_current: false,
                            clear_remembered: false,
                        }
                    }
                }
                None => SnapAction::Place {
                    rect: SnapZone::RightHalf.rect_in(work),
                    restore_first,
                    remember_current: win.state == WindowState::Normal,
                    clear_remembered: false,
                },
            }
        }
        SnapCommand::Up => match win.state {
            WindowState::Minimized => SnapAction::Restore,
            WindowState::Maximized => SnapAction::None,
            WindowState::Normal => match zone {
                Some(SnapZone::LeftHalf) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::TopLeft.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::RightHalf) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::TopRight.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::BottomLeft) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::LeftHalf.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::BottomRight) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::RightHalf.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                _ => {
                    if win.can_maximize {
                        SnapAction::Maximize
                    } else {
                        SnapAction::None
                    }
                }
            },
        },
        SnapCommand::Down => match win.state {
            WindowState::Minimized => SnapAction::None,
            WindowState::Maximized => SnapAction::Restore,
            WindowState::Normal => match zone {
                Some(SnapZone::TopLeft) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::LeftHalf.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::TopRight) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::RightHalf.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::LeftHalf) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::BottomLeft.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                Some(SnapZone::RightHalf) if win.can_resize => SnapAction::Place {
                    rect: SnapZone::BottomRight.rect_in(work),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                },
                _ => {
                    if win.can_minimize {
                        SnapAction::Minimize
                    } else {
                        SnapAction::None
                    }
                }
            },
        },
        SnapCommand::MoveMonitorLeft | SnapCommand::MoveMonitorRight => {
            if monitors.len() < 2 {
                return SnapAction::None;
            }
            let delta = if cmd == SnapCommand::MoveMonitorRight { 1isize } else { -1isize };
            let next_idx = (win.monitor_index as isize + delta).rem_euclid(monitors.len() as isize) as usize;
            let target = monitors[next_idx];
            if win.state == WindowState::Maximized {
                return SnapAction::MoveMaximized { target_work: target };
            }
            if let Some(z) = zone
                && win.can_resize
            {
                return SnapAction::Place {
                    rect: z.rect_in(target),
                    restore_first: false,
                    remember_current: false,
                    clear_remembered: false,
                };
            }
            SnapAction::Place {
                rect: translate_between_monitors(win.rect, work, target),
                restore_first,
                remember_current: false,
                clear_remembered: false,
            }
        }
    }
}

/// Translates a floating window from `from_work` to `to_work`, preserving its relative offset
/// and clamping its width/height to fit inside the target monitor's work area.
pub fn translate_between_monitors(rect: WorkRect, from_work: WorkRect, to_work: WorkRect) -> WorkRect {
    let w = rect.width().max(100).min(to_work.width().max(100));
    let h = rect.height().max(80).min(to_work.height().max(80));
    let rel_x = rect.left - from_work.left;
    let rel_y = rect.top - from_work.top;
    let max_left = (to_work.right - w).max(to_work.left);
    let max_top = (to_work.bottom - h).max(to_work.top);
    let left = (to_work.left + rel_x).clamp(to_work.left, max_left);
    let top = (to_work.top + rel_y).clamp(to_work.top, max_top);
    WorkRect::new(left, top, left + w, top + h)
}

/// Clamps `rect` so it stays inside `work` without changing its dimensions unless larger than `work`.
pub fn clamp_into(rect: WorkRect, work: WorkRect) -> WorkRect {
    let w = rect.width().max(100).min(work.width().max(100));
    let h = rect.height().max(80).min(work.height().max(80));
    let max_left = (work.right - w).max(work.left);
    let max_top = (work.bottom - h).max(work.top);
    let left = rect.left.clamp(work.left, max_left);
    let top = rect.top.clamp(work.top, max_top);
    WorkRect::new(left, top, left + w, top + h)
}

/// Expands a desired visible `target` rect to the outer `SetWindowPos` rect by adding back
/// the invisible DWM shadow border margins (`frame` inside `outer`).
pub fn adjust_for_frame(target: WorkRect, outer: WorkRect, frame: WorkRect) -> WorkRect {
    let pad_left = (frame.left - outer.left).clamp(0, 32);
    let pad_top = (frame.top - outer.top).clamp(0, 32);
    let pad_right = (outer.right - frame.right).clamp(0, 32);
    let pad_bottom = (outer.bottom - frame.bottom).clamp(0, 32);
    WorkRect::new(
        target.left - pad_left,
        target.top - pad_top,
        target.right + pad_right,
        target.bottom + pad_bottom,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const M1: WorkRect = WorkRect::new(0, 0, 1920, 1040);
    const M2: WorkRect = WorkRect::new(1920, 0, 3840, 1040);

    fn normal(rect: WorkRect, monitor_index: usize) -> WindowSnapshot {
        WindowSnapshot { rect, state: WindowState::Normal, monitor_index, can_resize: true, can_maximize: true, can_minimize: true }
    }

    #[test]
    fn left_right_and_unsnap_cycle_on_single_monitor() {
        let floating = WorkRect::new(200, 120, 1200, 820);
        let a = decide(normal(floating, 0), &[M1], None, SnapCommand::Left);
        assert_eq!(
            a,
            SnapAction::Place {
                rect: WorkRect::new(0, 0, 960, 1040),
                restore_first: false,
                remember_current: true,
                clear_remembered: false,
            }
        );

        // From LeftHalf, Win+Right restores the remembered floating rect.
        let snapped_left = normal(WorkRect::new(0, 0, 960, 1040), 0);
        let b = decide(snapped_left, &[M1], Some(floating), SnapCommand::Right);
        assert_eq!(
            b,
            SnapAction::Place {
                rect: floating,
                restore_first: false,
                remember_current: false,
                clear_remembered: true,
            }
        );

        // Without a remembered rect, Win+Right jumps straight to RightHalf.
        let c = decide(snapped_left, &[M1], None, SnapCommand::Right);
        assert_eq!(
            c,
            SnapAction::Place {
                rect: WorkRect::new(960, 0, 1920, 1040),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );
    }

    #[test]
    fn quarter_tiling_and_maximize_restore_minimize() {
        let left_half = normal(WorkRect::new(0, 0, 960, 1040), 0);
        assert_eq!(
            decide(left_half, &[M1], None, SnapCommand::Up),
            SnapAction::Place {
                rect: WorkRect::new(0, 0, 960, 520),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );
        let top_left = normal(WorkRect::new(0, 0, 960, 520), 0);
        assert_eq!(decide(top_left, &[M1], None, SnapCommand::Up), SnapAction::Maximize);
        assert_eq!(
            decide(top_left, &[M1], None, SnapCommand::Down),
            SnapAction::Place {
                rect: WorkRect::new(0, 0, 960, 1040),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );
        assert_eq!(
            decide(left_half, &[M1], None, SnapCommand::Down),
            SnapAction::Place {
                rect: WorkRect::new(0, 520, 960, 1040),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );
        let bottom_left = normal(WorkRect::new(0, 520, 960, 1040), 0);
        assert_eq!(decide(bottom_left, &[M1], None, SnapCommand::Down), SnapAction::Minimize);

        let maxed = WindowSnapshot { state: WindowState::Maximized, ..left_half };
        assert_eq!(decide(maxed, &[M1], None, SnapCommand::Down), SnapAction::Restore);
        assert_eq!(
            decide(maxed, &[M1], None, SnapCommand::Right),
            SnapAction::Place {
                rect: WorkRect::new(960, 0, 1920, 1040),
                restore_first: true,
                remember_current: false,
                clear_remembered: false,
            }
        );
    }

    #[test]
    fn multi_monitor_walk_and_shift_move_preserve_zone_and_wrap() {
        let right_m1 = normal(WorkRect::new(960, 0, 1920, 1040), 0);
        // Win+Right on right half of monitor 0 steps to left half of monitor 1.
        assert_eq!(
            decide(right_m1, &[M1, M2], None, SnapCommand::Right),
            SnapAction::Place {
                rect: WorkRect::new(1920, 0, 2880, 1040),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );

        // Win+Shift+Left from monitor 0 wraps around to monitor 1 and keeps RightHalf.
        assert_eq!(
            decide(right_m1, &[M1, M2], None, SnapCommand::MoveMonitorLeft),
            SnapAction::Place {
                rect: WorkRect::new(2880, 0, 3840, 1040),
                restore_first: false,
                remember_current: false,
                clear_remembered: false,
            }
        );

        // Maximized window moved to next monitor emits MoveMaximized.
        let maxed = WindowSnapshot { state: WindowState::Maximized, ..right_m1 };
        assert_eq!(decide(maxed, &[M1, M2], None, SnapCommand::MoveMonitorRight), SnapAction::MoveMaximized { target_work: M2 });
    }

    #[test]
    fn dwm_invisible_frame_padding_aligns_visible_edges_flush() {
        let target = WorkRect::new(0, 0, 960, 1040);
        // Typical Windows 11 DWM invisible 7px left/right/bottom shadow border
        let outer = WorkRect::new(100, 100, 900, 700);
        let frame = WorkRect::new(107, 100, 893, 693);
        assert_eq!(adjust_for_frame(target, outer, frame), WorkRect::new(-7, 0, 967, 1047));
    }
}
