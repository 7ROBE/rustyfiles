//! Explorer-free Virtual Desktops pure state machine (`rf-core`).
//!
//! Manages multiple desktops, per-desktop window membership and last-focused window,
//! pinned windows (visible on every desktop), safe desktop closing (migrating windows
//! to a neighbor so none are ever orphaned), and a plain-text crash-recovery journal of
//! currently hidden HWNDs.

use std::collections::HashSet;

/// Maximum number of virtual desktops allowed to keep Task View and shortcuts manageable.
pub const MAX_DESKTOPS: usize = 16;

/// One virtual desktop workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desktop {
    pub id: u64,
    pub name: String,
    /// Windows parked on this desktop while it is inactive (in z-order / MRU order).
    pub windows: Vec<isize>,
    /// Most recently focused window on this desktop, restored when switching back.
    pub last_focused: Option<isize>,
}

/// Lightweight snapshot of one desktop for Task View Desktop Strip and Dock pill UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopSummary {
    pub index: usize,
    pub id: u64,
    pub name: String,
    pub window_count: usize,
    pub active: bool,
}

/// Action plan computed by [`DesktopManager::plan_switch`] for the Win32 layer to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwitchPlan {
    pub from: usize,
    pub to: usize,
    /// Top-level HWNDs to hide (belonging to `from`, not pinned, not already on `to`).
    pub hide: Vec<isize>,
    /// Top-level HWNDs to show (belonging to `to`).
    pub show: Vec<isize>,
    /// Preferred HWND to restore focus to on `to`.
    pub focus: Option<isize>,
}

/// Result of moving a window onto a specific desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveAction {
    /// Window stayed on the same desktop or target was out of range.
    Noop,
    /// Window moved from the active desktop to an inactive one — hide it now.
    HideNow,
    /// Window moved from an inactive desktop onto the active one — show it now.
    ShowNow,
    /// Window moved between two inactive desktops — state updated, no visibility change needed.
    UpdatedHidden,
}

#[derive(Debug, Clone)]
pub struct DesktopManager {
    desktops: Vec<Desktop>,
    active: usize,
    next_id: u64,
    pinned: Vec<isize>,
}

impl Default for DesktopManager {
    fn default() -> Self {
        Self::new("Desktop")
    }
}

impl DesktopManager {
    pub fn new(default_prefix: &str) -> Self {
        let prefix = if default_prefix.trim().is_empty() { "Desktop" } else { default_prefix.trim() };
        Self {
            desktops: vec![Desktop {
                id: 1,
                name: format!("{prefix} 1"),
                windows: Vec::new(),
                last_focused: None,
            }],
            active: 0,
            next_id: 2,
            pinned: Vec::new(),
        }
    }

    pub fn count(&self) -> usize {
        self.desktops.len()
    }

    pub fn active_index(&self) -> usize {
        self.active
    }

    pub fn active_desktop(&self) -> &Desktop {
        &self.desktops[self.active]
    }

    pub fn desktop(&self, index: usize) -> Option<&Desktop> {
        self.desktops.get(index)
    }

    pub fn prev_index(&self) -> Option<usize> {
        self.active.checked_sub(1)
    }

    pub fn next_index(&self) -> Option<usize> {
        (self.active + 1 < self.desktops.len()).then_some(self.active + 1)
    }

    /// Creates a new empty desktop and returns its index (or `None` if already at [`MAX_DESKTOPS`]).
    pub fn create_desktop(&mut self, default_prefix: &str) -> Option<usize> {
        if self.desktops.len() >= MAX_DESKTOPS {
            return None;
        }
        let id = self.next_id;
        self.next_id += 1;
        let prefix = if default_prefix.trim().is_empty() { "Desktop" } else { default_prefix.trim() };
        self.desktops.push(Desktop {
            id,
            name: format!("{prefix} {id}"),
            windows: Vec::new(),
            last_focused: None,
        });
        Some(self.desktops.len() - 1)
    }

    /// Reorders desktop `from` to index `to`, keeping `self.active` pointing to the same workspace.
    pub fn reorder_desktop(&mut self, from: usize, to: usize) -> bool {
        if from >= self.desktops.len() || to >= self.desktops.len() || from == to {
            return false;
        }
        let item = self.desktops.remove(from);
        self.desktops.insert(to, item);
        if self.active == from {
            self.active = to;
        } else if from < self.active && to >= self.active {
            self.active -= 1;
        } else if from > self.active && to <= self.active {
            self.active += 1;
        }
        true
    }

    /// Returns the parked window HWNDs stored on desktop `index`.
    pub fn desktop_windows(&self, index: usize) -> Vec<isize> {
        self.desktops.get(index).map(|d| d.windows.clone()).unwrap_or_default()
    }

    /// Renames desktop `index`. Rejects empty names and clamps to 40 chars.
    pub fn rename_desktop(&mut self, index: usize, name: &str) -> bool {
        let Some(d) = self.desktops.get_mut(index) else { return false };
        let trimmed: String = name.trim().chars().take(40).collect();
        if trimmed.is_empty() || d.name == trimmed {
            return false;
        }
        d.name = trimmed;
        true
    }

    /// Plans switching from the active desktop to `target`.
    /// `current_visible` is the list of currently visible manageable top-level HWNDs.
    pub fn plan_switch(
        &mut self,
        target: usize,
        current_visible: &[isize],
        current_focus: Option<isize>,
    ) -> Option<SwitchPlan> {
        if target >= self.desktops.len() || target == self.active {
            return None;
        }
        let from = self.active;
        let pinned: HashSet<isize> = self.pinned.iter().copied().collect();

        // Snapshot live windows currently visible on `from` (excluding pinned windows).
        let mut from_wins = Vec::with_capacity(current_visible.len());
        let mut seen = HashSet::new();
        for &h in current_visible {
            if h != 0 && !pinned.contains(&h) && seen.insert(h) {
                from_wins.push(h);
            }
        }
        // Remove any of these live HWNDs from other desktops to prevent duplicates if an app jumped.
        for (i, d) in self.desktops.iter_mut().enumerate() {
            if i != from {
                d.windows.retain(|h| !seen.contains(h));
                if d.last_focused.is_some_and(|f| seen.contains(&f)) {
                    d.last_focused = None;
                }
            }
        }
        self.desktops[from].windows = from_wins.clone();
        self.desktops[from].last_focused = current_focus.filter(|h| *h != 0 && !pinned.contains(h) && seen.contains(h));

        let show: Vec<isize> = self.desktops[target]
            .windows
            .iter()
            .copied()
            .filter(|h| *h != 0 && !pinned.contains(h))
            .collect();
        let show_set: HashSet<isize> = show.iter().copied().collect();
        let hide: Vec<isize> = from_wins.into_iter().filter(|h| !show_set.contains(h)).collect();
        let focus = self.desktops[target]
            .last_focused
            .filter(|h| show_set.contains(h))
            .or_else(|| show.first().copied());

        self.active = target;
        Some(SwitchPlan { from, to: target, hide, show, focus })
    }

    /// Closes desktop `index` (refusing if it is the last remaining desktop).
    /// All windows on `index` migrate cleanly to its neighbor desktop (`index.saturating_sub(1)`).
    /// Returns `(windows_to_show_now, new_active_index, focus_candidate)`.
    pub fn close_desktop(
        &mut self,
        index: usize,
        current_visible: &[isize],
    ) -> Option<(Vec<isize>, usize, Option<isize>)> {
        if self.desktops.len() <= 1 || index >= self.desktops.len() {
            return None;
        }
        let pinned: HashSet<isize> = self.pinned.iter().copied().collect();
        let closing_active = index == self.active;
        let removed = self.desktops.remove(index);

        let neighbor = index.saturating_sub(1).min(self.desktops.len() - 1);
        if self.active > index {
            self.active -= 1;
        } else if closing_active {
            self.active = neighbor;
        }

        // If we closed the active desktop, its visible windows are already on screen; merge the
        // neighbor's parked windows onto the screen too so nothing disappears!
        if closing_active {
            let live: HashSet<isize> = current_visible.iter().copied().filter(|h| *h != 0 && !pinned.contains(h)).collect();
            let to_show: Vec<isize> = self.desktops[self.active]
                .windows
                .iter()
                .copied()
                .filter(|h| *h != 0 && !pinned.contains(h) && !live.contains(h))
                .collect();
            let focus = self.desktops[self.active].last_focused.filter(|h| to_show.contains(h)).or_else(|| to_show.first().copied());
            // Keep merged windows in active desktop's list as well.
            for &h in current_visible {
                if h != 0 && !pinned.contains(&h) && !self.desktops[self.active].windows.contains(&h) {
                    self.desktops[self.active].windows.push(h);
                }
            }
            return Some((to_show, self.active, focus));
        }

        // Closing an inactive desktop: move its parked windows onto neighbor.
        let mut to_show = Vec::new();
        for h in removed.windows {
            if h == 0 || pinned.contains(&h) {
                continue;
            }
            if !self.desktops[neighbor].windows.contains(&h) {
                self.desktops[neighbor].windows.push(h);
            }
            if neighbor == self.active {
                to_show.push(h);
            }
        }
        let focus = if neighbor == self.active { to_show.first().copied() } else { None };
        Some((to_show, self.active, focus))
    }

    /// Moves `hwnd` to desktop `target`. Unpins `hwnd` if it was pinned.
    pub fn move_window(&mut self, hwnd: isize, target: usize, is_currently_visible: bool) -> MoveAction {
        if hwnd == 0 || target >= self.desktops.len() {
            return MoveAction::Noop;
        }
        self.pinned.retain(|&h| h != hwnd);
        let was_on_inactive = self
            .desktops
            .iter()
            .enumerate()
            .find(|&(i, d)| i != self.active && d.windows.contains(&hwnd))
            .map(|(i, _)| i);

        for d in &mut self.desktops {
            d.windows.retain(|&h| h != hwnd);
            if d.last_focused == Some(hwnd) {
                d.last_focused = None;
            }
        }

        if target == self.active {
            if !self.desktops[target].windows.contains(&hwnd) {
                self.desktops[target].windows.push(hwnd);
            }
            if was_on_inactive.is_some() && !is_currently_visible {
                MoveAction::ShowNow
            } else {
                MoveAction::Noop
            }
        } else {
            self.desktops[target].windows.push(hwnd);
            if is_currently_visible {
                MoveAction::HideNow
            } else {
                MoveAction::UpdatedHidden
            }
        }
    }

    /// Toggles whether `hwnd` is pinned across all desktops. Returns new pinned state.
    pub fn toggle_pin(&mut self, hwnd: isize) -> bool {
        if hwnd == 0 {
            return false;
        }
        if let Some(pos) = self.pinned.iter().position(|&h| h == hwnd) {
            self.pinned.remove(pos);
            false
        } else {
            self.pinned.push(hwnd);
            for d in &mut self.desktops {
                d.windows.retain(|&h| h != hwnd);
            }
            true
        }
    }

    pub fn is_pinned(&self, hwnd: isize) -> bool {
        self.pinned.contains(&hwnd)
    }

    /// Removes dead HWNDs (closed windows) from all inactive desktops and the pinned set.
    pub fn prune_dead(&mut self, alive: impl Fn(isize) -> bool) {
        self.pinned.retain(|&h| alive(h));
        for d in &mut self.desktops {
            d.windows.retain(|&h| alive(h));
            if d.last_focused.is_some_and(|h| !alive(h)) {
                d.last_focused = None;
            }
        }
    }

    /// Returns all HWNDs currently parked (hidden) on inactive desktops.
    pub fn all_hidden_windows(&self) -> Vec<isize> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for (i, d) in self.desktops.iter().enumerate() {
            if i == self.active {
                continue;
            }
            for &h in &d.windows {
                if h != 0 && seen.insert(h) {
                    out.push(h);
                }
            }
        }
        out
    }

    /// Whether `hwnd` is currently parked on an inactive desktop.
    pub fn is_hidden(&self, hwnd: isize) -> bool {
        self.desktops
            .iter()
            .enumerate()
            .any(|(i, d)| i != self.active && d.windows.contains(&hwnd))
    }

    /// Summaries of all desktops for Task View & Dock pill UI.
    /// `live_on_active` is the current visible window count on the active desktop.
    pub fn summaries(&self, live_on_active: usize) -> Vec<DesktopSummary> {
        self.desktops
            .iter()
            .enumerate()
            .map(|(index, d)| DesktopSummary {
                index,
                id: d.id,
                name: d.name.clone(),
                window_count: if index == self.active { live_on_active } else { d.windows.len() },
                active: index == self.active,
            })
            .collect()
    }

    /// Returns desktop names for optional persistence.
    pub fn names(&self) -> Vec<String> {
        self.desktops.iter().map(|d| d.name.clone()).collect()
    }
}

/// Serializes hidden HWNDs into a simple newline-separated crash-recovery journal.
pub fn serialize_journal(hidden: &[isize]) -> String {
    let mut out = String::new();
    for &h in hidden {
        if h != 0 {
            out.push_str(&format!("{h}\n"));
        }
    }
    out
}

/// Parses hidden HWNDs from a crash-recovery journal (ignoring malformed or zero lines).
pub fn parse_journal(text: &str) -> Vec<isize> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        if let Ok(h) = line.trim().parse::<isize>() {
            if h != 0 && seen.insert(h) {
                out.push(h);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_switch_and_restore_focus_preserves_windows_per_desktop() {
        let mut mgr = DesktopManager::new("Desktop");
        assert_eq!(mgr.count(), 1);
        assert_eq!(mgr.active_index(), 0);
        assert_eq!(mgr.prev_index(), None);
        assert_eq!(mgr.next_index(), None);

        let d2 = mgr.create_desktop("Desktop").unwrap();
        assert_eq!(d2, 1);
        assert_eq!(mgr.next_index(), Some(1));

        // Switch from Desktop 1 (with windows 100, 200; focus 200) to empty Desktop 2.
        let p1 = mgr.plan_switch(1, &[100, 200], Some(200)).unwrap();
        assert_eq!(p1.from, 0);
        assert_eq!(p1.to, 1);
        assert_eq!(p1.hide, vec![100, 200]);
        assert!(p1.show.is_empty());
        assert_eq!(p1.focus, None);
        assert_eq!(mgr.all_hidden_windows(), vec![100, 200]);

        // Open window 300 on Desktop 2 and switch back to Desktop 1.
        let p2 = mgr.plan_switch(0, &[300], Some(300)).unwrap();
        assert_eq!(p2.hide, vec![300]);
        assert_eq!(p2.show, vec![100, 200]);
        assert_eq!(p2.focus, Some(200));
        assert_eq!(mgr.all_hidden_windows(), vec![300]);
    }

    #[test]
    fn pinned_windows_are_never_hidden_on_switch() {
        let mut mgr = DesktopManager::new("Desktop");
        mgr.create_desktop("Desktop").unwrap();
        assert!(mgr.toggle_pin(100));
        assert!(mgr.is_pinned(100));

        let plan = mgr.plan_switch(1, &[100, 200], Some(100)).unwrap();
        assert_eq!(plan.hide, vec![200]);
        assert!(!plan.hide.contains(&100));
        assert!(!mgr.is_hidden(100));
        assert!(mgr.is_hidden(200));

        assert!(!mgr.toggle_pin(100));
        assert!(!mgr.is_pinned(100));
    }

    #[test]
    fn closing_desktop_migrates_windows_to_neighbor_without_orphaning() {
        let mut mgr = DesktopManager::new("Desktop");
        assert!(mgr.close_desktop(0, &[100]).is_none(), "cannot close the only desktop");

        mgr.create_desktop("Desktop").unwrap();
        mgr.plan_switch(1, &[100, 200], Some(100)).unwrap();
        // Close active Desktop 2 while window 300 is open on it -> Desktop 1's 100 & 200 reappear!
        let (to_show, active, focus) = mgr.close_desktop(1, &[300]).unwrap();
        assert_eq!(active, 0);
        assert_eq!(to_show, vec![100, 200]);
        assert_eq!(focus, Some(100));
        assert_eq!(mgr.count(), 1);
    }

    #[test]
    fn move_window_between_desktops_and_journal_roundtrip() {
        let mut mgr = DesktopManager::new("Desktop");
        mgr.create_desktop("Desktop").unwrap();
        assert_eq!(mgr.move_window(555, 1, true), MoveAction::HideNow);
        assert!(mgr.is_hidden(555));
        assert_eq!(mgr.move_window(555, 0, false), MoveAction::ShowNow);
        assert!(!mgr.is_hidden(555));

        let text = serialize_journal(&[111, 222, 0, 111]);
        assert_eq!(parse_journal(&text), vec![111, 222]);
    }

    #[test]
    fn rename_and_prune_dead_work_cleanly() {
        let mut mgr = DesktopManager::new("Desktop");
        assert!(!mgr.rename_desktop(0, "   "));
        assert!(mgr.rename_desktop(0, "  Work  "));
        assert_eq!(mgr.active_desktop().name, "Work");

        mgr.create_desktop("Desktop").unwrap();
        mgr.plan_switch(1, &[10, 20], Some(20)).unwrap();
        mgr.prune_dead(|h| h == 10);
        assert_eq!(mgr.all_hidden_windows(), vec![10]);
        assert_eq!(mgr.desktop(0).unwrap().last_focused, None);
    }

    #[test]
    fn reordering_desktops_preserves_active_and_windows() {
        let mut mgr = DesktopManager::new("Desktop");
        mgr.create_desktop("Desktop").unwrap();
        mgr.create_desktop("Desktop").unwrap();
        mgr.rename_desktop(0, "One");
        mgr.rename_desktop(1, "Two");
        mgr.rename_desktop(2, "Three");
        mgr.plan_switch(1, &[100], Some(100)).unwrap(); // active is "Two" (idx 1)

        assert!(mgr.reorder_desktop(1, 2)); // move active "Two" to end
        assert_eq!(mgr.active_index(), 2);
        assert_eq!(mgr.active_desktop().name, "Two");
        assert_eq!(mgr.names(), vec!["One", "Three", "Two"]);

        assert!(mgr.reorder_desktop(0, 2)); // move "One" after "Two" -> active shifts 2 -> 1
        assert_eq!(mgr.active_index(), 1);
        assert_eq!(mgr.active_desktop().name, "Two");
        assert_eq!(mgr.names(), vec!["Three", "Two", "One"]);
        assert!(!mgr.reorder_desktop(1, 1));
    }
}
