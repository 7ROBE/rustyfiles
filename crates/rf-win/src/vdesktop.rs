//! Pure-Rust Explorer-free Virtual Desktops engine for Windows (`rf-win`).
//!
//! Uses `SetWindowPos(..., SWP_HIDEWINDOW / SWP_SHOWWINDOW | SWP_NOACTIVATE)` to park windows on
//! inactive desktops without depending on `explorer.exe` or `DWMWA_CLOAK` (which returns
//! `E_ACCESSDENIED` cross-process on Windows 11). Writes a crash-recovery journal of hidden HWNDs
//! on every switch and restores any leftover HWNDs on startup or clean shutdown so no window can
//! ever become orphaned.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::Mutex;
use rf_core::vdesktop::{DesktopManager, DesktopSummary, MoveAction, parse_journal, serialize_journal};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsWindow, IsWindowVisible, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SetWindowPos,
};

use crate::switcher::{ComRoute, Options, is_shell_window};

struct State {
    mgr: DesktopManager,
    journal_path: Option<PathBuf>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static REV: AtomicU64 = AtomicU64::new(1);
static ENABLED: AtomicBool = AtomicBool::new(true);
static SWITCHING: AtomicBool = AtomicBool::new(false);

/// True while a desktop switch is hiding/showing windows (so window-animation hooks ignore those hides).
pub fn is_switching() -> bool {
    SWITCHING.load(Ordering::Acquire)
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(State { mgr: DesktopManager::new("Desktop"), journal_path: None }))
}

fn bump() {
    REV.fetch_add(1, Ordering::Release);
}

/// Monotonic revision bumped whenever desktops change (switch, create, close, rename, move, pin).
pub fn revision() -> u64 {
    REV.load(Ordering::Acquire)
}

/// Enables or disables RustyFiles' Explorer-free Virtual Desktops engine.
/// Disabling immediately unhides any parked windows so nothing stays hidden.
pub fn set_enabled(on: bool) {
    let prev = ENABLED.swap(on, Ordering::SeqCst);
    if prev && !on {
        restore_all_hidden();
    }
}

pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

fn hwnd(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn is_alive(h: isize) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd(h))) }.as_bool()
}

fn is_visible(h: isize) -> bool {
    is_alive(h) && unsafe { IsWindowVisible(hwnd(h)) }.as_bool()
}

fn hide_window(h: isize) {
    if !is_alive(h) {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd(h),
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

fn show_window(h: isize) {
    if !is_alive(h) {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd(h),
            None,
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

fn write_journal(path: Option<&Path>, hidden: &[isize]) {
    let Some(p) = path else { return };
    if hidden.is_empty() {
        let _ = std::fs::remove_file(p);
        return;
    }
    if let Some(parent) = p.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(p, serialize_journal(hidden));
}

/// Initializes the journal path and recovers any HWNDs left hidden by a prior crash.
pub fn init(journal_path: PathBuf) {
    if let Ok(text) = std::fs::read_to_string(&journal_path) {
        let orphaned = parse_journal(&text);
        if !orphaned.is_empty() {
            log::info!("vdesktop: recovering {} window(s) from prior journal", orphaned.len());
            for h in orphaned {
                show_window(h);
            }
        }
        let _ = std::fs::remove_file(&journal_path);
    }
    let mut s = state().lock();
    s.journal_path = Some(journal_path);
}

/// Clean shutdown: unhides every window parked on inactive desktops and removes the journal.
pub fn shutdown() {
    restore_all_hidden();
}

/// Immediately restores all hidden windows across inactive desktops and clears the journal.
pub fn restore_all_hidden() {
    let (hidden, path) = {
        let mut s = state().lock();
        let h = s.mgr.all_hidden_windows();
        let p = s.journal_path.clone();
        s.mgr = DesktopManager::new("Desktop");
        (h, p)
    };
    for h in hidden {
        show_window(h);
    }
    write_journal(path.as_deref(), &[]);
    bump();
}

/// Collects currently visible manageable top-level windows using the switcher's own battle-tested
/// rules (excluding shell windows, dock islands, desktop cover, tool windows, and pinned windows).
fn collect_visible_manageable() -> Vec<isize> {
    let listing = crate::switcher::list(ComRoute::OwnThread, Options::default());
    listing
        .items
        .into_iter()
        .map(|it| it.hwnd)
        .filter(|&h| h != 0 && !is_shell_window(h) && is_alive(h))
        .collect()
}

/// Switches to desktop `target` (0-based). Returns `true` if a switch occurred.
pub fn switch_to(target: usize) -> bool {
    if !is_enabled() {
        return false;
    }
    let visible = collect_visible_manageable();
    let fg = crate::dock::foreground_root();
    let focus_in = (fg != 0 && !is_shell_window(fg)).then_some(fg);

    let (prev_active, plan, journal_hidden, journal_path) = {
        let mut s = state().lock();
        s.mgr.prune_dead(is_alive);
        let prev = s.mgr.active_index();
        let Some(plan) = s.mgr.plan_switch(target, &visible, focus_in) else {
            return false;
        };
        let hidden = s.mgr.all_hidden_windows();
        let path = s.journal_path.clone();
        (prev, plan, hidden, path)
    };

    crate::winanim::emit_workspace_switch(target > prev_active);
    // Write journal BEFORE hiding so even an instant power loss can recover every window.
    write_journal(journal_path.as_deref(), &journal_hidden);
    SWITCHING.store(true, Ordering::Release);
    for h in &plan.show {
        show_window(*h);
    }
    for h in &plan.hide {
        hide_window(*h);
    }
    SWITCHING.store(false, Ordering::Release);
    if let Some(f) = plan.focus {
        if is_alive(f) {
            crate::window::bring_to_front_quietly(f);
        }
    }
    bump();
    crate::tiling::on_desktop_changed();
    true
}

/// Switches to the previous desktop (`Win+Ctrl+Left`).
pub fn switch_prev() -> bool {
    let target = { state().lock().mgr.prev_index() };
    target.is_some_and(switch_to)
}

/// Switches to the next desktop (`Win+Ctrl+Right`).
pub fn switch_next() -> bool {
    let target = { state().lock().mgr.next_index() };
    target.is_some_and(switch_to)
}

/// Creates a new desktop and immediately switches to it (`Win+Ctrl+D`).
pub fn create_and_switch(default_prefix: &str) -> Option<usize> {
    if !is_enabled() {
        return None;
    }
    let idx = {
        let mut s = state().lock();
        s.mgr.create_desktop(default_prefix)?
    };
    bump();
    switch_to(idx);
    Some(idx)
}

/// Creates a new desktop without switching (used by Task View `+ New desktop` when desired).
pub fn create_desktop(default_prefix: &str) -> Option<usize> {
    if !is_enabled() {
        return None;
    }
    let idx = {
        let mut s = state().lock();
        s.mgr.create_desktop(default_prefix)?
    };
    bump();
    Some(idx)
}

/// Renames desktop `index`.
pub fn rename_desktop(index: usize, name: &str) -> bool {
    let changed = {
        let mut s = state().lock();
        s.mgr.rename_desktop(index, name)
    };
    if changed {
        bump();
    }
    changed
}

/// Closes desktop `index`, migrating its windows to a neighbor so none are lost.
pub fn close_desktop(index: usize) -> bool {
    if !is_enabled() {
        return false;
    }
    let visible = collect_visible_manageable();
    let (to_show, focus, hidden, path) = {
        let mut s = state().lock();
        s.mgr.prune_dead(is_alive);
        let Some((to_show, _active, focus)) = s.mgr.close_desktop(index, &visible) else {
            return false;
        };
        (to_show, focus, s.mgr.all_hidden_windows(), s.journal_path.clone())
    };
    for h in &to_show {
        show_window(*h);
    }
    write_journal(path.as_deref(), &hidden);
    if let Some(f) = focus {
        if is_alive(f) {
            crate::window::bring_to_front_quietly(f);
        }
    }
    bump();
    true
}

/// Closes the currently active desktop (`Win+Ctrl+F4`).
pub fn close_current() -> bool {
    let active = active_index();
    close_desktop(active)
}

/// Moves `hwnd` onto desktop `target`, hiding or showing it immediately as needed.
pub fn move_window(hwnd: isize, target: usize) -> bool {
    if !is_enabled() || !is_alive(hwnd) || is_shell_window(hwnd) {
        return false;
    }
    let vis = is_visible(hwnd);
    let (action, hidden, path) = {
        let mut s = state().lock();
        s.mgr.prune_dead(is_alive);
        let action = s.mgr.move_window(hwnd, target, vis);
        (action, s.mgr.all_hidden_windows(), s.journal_path.clone())
    };
    match action {
        MoveAction::Noop => return false,
        MoveAction::HideNow => {
            write_journal(path.as_deref(), &hidden);
            hide_window(hwnd);
        }
        MoveAction::ShowNow => {
            show_window(hwnd);
            write_journal(path.as_deref(), &hidden);
        }
        MoveAction::UpdatedHidden => {
            write_journal(path.as_deref(), &hidden);
        }
    }
    bump();
    true
}

/// Toggles pinning `hwnd` across all virtual desktops. Returns new pinned state.
pub fn toggle_pin(hwnd: isize) -> bool {
    let (pinned, hidden, path) = {
        let mut s = state().lock();
        let pinned = s.mgr.toggle_pin(hwnd);
        (pinned, s.mgr.all_hidden_windows(), s.journal_path.clone())
    };
    if pinned && is_alive(hwnd) && !is_visible(hwnd) {
        show_window(hwnd);
    }
    write_journal(path.as_deref(), &hidden);
    bump();
    pinned
}

pub fn is_pinned(hwnd: isize) -> bool {
    state().lock().mgr.is_pinned(hwnd)
}

pub fn is_hidden_on_other_desktop(hwnd: isize) -> bool {
    state().lock().mgr.is_hidden(hwnd)
}

pub fn active_index() -> usize {
    state().lock().mgr.active_index()
}

pub fn count() -> usize {
    state().lock().mgr.count()
}

pub fn active_name() -> String {
    state().lock().mgr.active_desktop().name.clone()
}

/// Summaries of all desktops for Task View & Dock pill UI.
pub fn summaries(live_on_active: usize) -> Vec<DesktopSummary> {
    let mut s = state().lock();
    s.mgr.prune_dead(is_alive);
    s.mgr.summaries(live_on_active)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_recovery_clears_stale_file_cleanly() {
        let dir = std::env::temp_dir().join(format!("rf-vdesk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let j = dir.join("vdesktop-hidden.txt");
        // Non-existent HWND (999999999) is safely skipped by IsWindow check.
        std::fs::write(&j, "999999999\n").unwrap();
        init(j.clone());
        assert!(!j.exists(), "stale journal should be cleared after recovery");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
