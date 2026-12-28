//! Win32 event-driven Hybrid Window Tiling & Shift-Drag Drop-Zone engine (`rf-win`).
//!
//! Pure Rust, zero DLL injection, 0% idle CPU:
//! - Uses `SetWinEventHook` (`EVENT_OBJECT_SHOW`, `EVENT_OBJECT_DESTROY`, `EVENT_SYSTEM_FOREGROUND`,
//!   `EVENT_SYSTEM_MINIMIZESTART/END`, `EVENT_SYSTEM_MOVESIZESTART/END`) to maintain auto-tiled
//!   workspaces (`BSP`, `MasterStack`, `Columns`, `Monocle`) per `(monitor, virtual_desktop)`.
//! - Applies DWM `DWMWA_EXTENDED_FRAME_BOUNDS` border compensation so tiled windows align cleanly
//!   with razor-sharp pixel gaps.
//! - Coordinates focused-window accent borders cleanly with `crate::winborders::set_active_override`.
//! - Drives an on-demand Shift-drag timer (active ONLY while dragging a window) to report live
//!   hovered drop zones to `rf-app`'s transparent HyperGlass overlay and snap cleanly on release.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;

use parking_lot::Mutex;
use rf_core::tiling::{
    Direction, TileRect, TilingManager, TilingMode, WorkspaceKey, ZoneRect, default_custom_zones,
    find_neighbor, hit_zone, parse_zones,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetMessageW,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
    IsWindowVisible, IsZoomed, KillTimer, MSG, OBJID_WINDOW, PostThreadMessageW, SW_RESTORE,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetTimer, SetWindowPos, ShowWindow,
    TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT, WM_TIMER,
    WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_THICKFRAME,
};

use crate::dock::layout::Rect;
use crate::dock::winmove::{self, Screen};
use crate::switcher::{ComRoute, Options, is_shell_window};

/// Default excluded `.exe` names that should never be force-tiled.
pub const DEFAULT_EXCLUDED: &[&str] = &["Taskmgr.exe", "SnippingTool.exe"];

const VK_SHIFT_I32: i32 = 0x10;
const DRAG_TIMER_ID: usize = 1;
const DRAG_POLL_MS: u32 = 30;

/// Live configuration mirrored from Settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub default_mode: TilingMode,
    pub gap: i32,
    pub active_border: bool,
    pub shift_drag: bool,
    pub exclusions: Vec<String>,
    pub custom_zones: Vec<ZoneRect>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: true,
            default_mode: TilingMode::Floating,
            gap: 8,
            active_border: true,
            shift_drag: true,
            exclusions: DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect(),
            custom_zones: default_custom_zones(),
        }
    }
}

/// Live snapshot for the Shift-drag transparent HyperGlass drop-zone overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct DragOverlayState {
    pub hwnd: isize,
    pub monitor: isize,
    pub work: TileRect,
    pub scale: f32,
    pub zones: Vec<ZoneRect>,
    pub hovered: Option<usize>,
    pub gap: i32,
}

struct Engine {
    cfg: Config,
    mgr: TilingManager,
    drag_overlay: Option<DragOverlayState>,
    drag_listener: Option<Arc<dyn Fn() + Send + Sync>>,
    thread: Option<JoinHandle<()>>,
    /// Guard to suppress recursive retiles triggered by our own `SetWindowPos`.
    applying: bool,
}

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static REV: AtomicU64 = AtomicU64::new(1);
static DRAG_HWND: AtomicIsize = AtomicIsize::new(0);
static DRAG_TIMER_ACTIVE: AtomicBool = AtomicBool::new(false);

fn engine() -> &'static Mutex<Engine> {
    ENGINE.get_or_init(|| {
        let cfg = Config::default();
        let mgr = TilingManager::new(cfg.default_mode, cfg.gap, cfg.gap);
        Mutex::new(Engine {
            cfg,
            mgr,
            drag_overlay: None,
            drag_listener: None,
            thread: None,
            applying: false,
        })
    })
}

fn bump() {
    REV.fetch_add(1, Ordering::Release);
}

/// Monotonic revision bumped whenever tiling mode, layout, or zones change.
pub fn revision() -> u64 {
    REV.load(Ordering::Acquire)
}

/// Parses comma/newline-separated process exclusion names. Pure.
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

/// Registers a wake callback notified whenever the Shift-drag overlay state changes.
pub fn set_drag_listener(cb: Arc<dyn Fn() + Send + Sync>) {
    engine().lock().drag_listener = Some(cb);
}

fn notify_drag_listener() {
    let cb = engine().lock().drag_listener.clone();
    if let Some(f) = cb {
        f();
    }
}

/// Current Shift-drag drop-zone overlay state (`None` when not Shift-dragging).
pub fn drag_overlay_state() -> Option<DragOverlayState> {
    engine().lock().drag_overlay.clone()
}

fn to_tile_rect(r: Rect) -> TileRect {
    TileRect::new(r.left, r.top, r.right, r.bottom)
}

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn is_alive(h: isize) -> bool {
    h != 0 && unsafe { IsWindow(Some(hwnd_of(h))) }.as_bool()
}

fn exe_name_of_hwnd(h: HWND) -> Option<String> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    crate::tasklist::exe_of(pid).and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
}

/// Pure eligibility rule deciding whether a window can be auto-tiled.
pub fn is_tileable_style(style: u32, ex_style: u32, is_shell: bool, exe: Option<&str>, exclusions: &[String]) -> bool {
    if is_shell {
        return false;
    }
    if style & WS_CHILD.0 != 0 || ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    // Must be a resizable top-level application window (skips fixed dialogs, splash screens, popups).
    if style & WS_THICKFRAME.0 == 0 || (style & (WS_CAPTION.0 | WS_MAXIMIZEBOX.0) == 0) {
        return false;
    }
    if let Some(name) = exe {
        let lower = name.to_ascii_lowercase();
        if exclusions.iter().any(|ex| ex.eq_ignore_ascii_case(&lower)) {
            return false;
        }
    }
    true
}

fn is_tileable_hwnd(raw: isize, exclusions: &[String]) -> bool {
    if raw == 0 || !is_alive(raw) {
        return false;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    let is_shell = is_shell_window(raw);
    let exe = exe_name_of_hwnd(h);
    is_tileable_style(style, ex_style, is_shell, exe.as_deref(), exclusions)
}

fn monitor_of(raw: isize) -> Option<Screen> {
    let hmon = crate::switcher::monitor_handle_of_window(raw);
    let screens = winmove::screens();
    screens.iter().copied().find(|s| s.handle == hmon).or_else(|| screens.into_iter().find(|s| s.primary))
}

fn screen_at_cursor() -> Option<(Screen, i32, i32)> {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return None;
    }
    let screens = winmove::screens();
    let s = screens
        .iter()
        .copied()
        .find(|s| pt.x >= s.rect.left && pt.x < s.rect.right && pt.y >= s.rect.top && pt.y < s.rect.bottom)
        .or_else(|| screens.into_iter().find(|s| s.primary))?;
    Some((s, pt.x, pt.y))
}

/// Computes the invisible DWM shadow margin `(left, top, right, bottom)` for `hwnd`.
fn dwm_frame_margins(h: HWND) -> (i32, i32, i32, i32) {
    let mut win_r = RECT::default();
    let mut ext_r = RECT::default();
    if unsafe { GetWindowRect(h, &mut win_r) }.is_err() {
        return (0, 0, 0, 0);
    }
    let ok = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut ext_r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if !ok {
        return (0, 0, 0, 0);
    }
    let ml = (ext_r.left - win_r.left).clamp(0, 24);
    let mt = (ext_r.top - win_r.top).clamp(0, 24);
    let mr = (win_r.right - ext_r.right).clamp(0, 24);
    let mb = (win_r.bottom - ext_r.bottom).clamp(0, 24);
    (ml, mt, mr, mb)
}

/// Moves and resizes `raw` to exact visual rectangle `target`, compensating for Windows 11's
/// invisible DWM shadow margins so adjacent tiled windows have crisp, exact pixel gaps.
pub fn snap_window_to_rect(raw: isize, target: TileRect) -> bool {
    if raw == 0 || !is_alive(raw) || is_shell_window(raw) {
        return false;
    }
    let h = hwnd_of(raw);
    if unsafe { IsZoomed(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() {
        unsafe {
            let _ = ShowWindow(h, SW_RESTORE);
        }
    }
    let (ml, mt, mr, mb) = dwm_frame_margins(h);
    let x = target.left - ml;
    let y = target.top - mt;
    let w = (target.width() + ml + mr).max(120);
    let h_px = (target.height() + mt + mb).max(80);
    unsafe { SetWindowPos(h, None, x, y, w, h_px, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok() }
}

fn accent_colorref() -> u32 {
    let rgb = crate::accent::override_color()
        .or_else(|| crate::accent::system_palette().map(|p| p.light2()))
        .unwrap_or(0x4CC2FF);
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    (b << 16) | (g << 8) | r
}

fn update_active_border_for(fg: isize) {
    let (enabled, active_border, is_tiled) = {
        let e = engine().lock();
        if !e.cfg.enabled || !e.cfg.active_border || fg == 0 || is_shell_window(fg) || e.mgr.is_floating(fg) {
            (e.cfg.enabled, e.cfg.active_border, false)
        } else {
            let mon = crate::switcher::monitor_handle_of_window(fg);
            let key = WorkspaceKey { monitor: mon, desktop: crate::vdesktop::active_index() };
            (e.cfg.enabled, e.cfg.active_border, e.mgr.mode(key).is_auto())
        }
    };
    if enabled && active_border && is_tiled && is_alive(fg) {
        crate::winborders::set_active_override(Some((fg, accent_colorref())));
    } else {
        crate::winborders::set_active_override(None);
    }
}

fn visible_tileable_on_monitor(mon: isize, exclusions: &[String]) -> Vec<isize> {
    let listing = crate::switcher::list(ComRoute::OwnThread, Options::default());
    listing
        .items
        .into_iter()
        .filter(|it| it.monitor == mon && is_tileable_hwnd(it.hwnd, exclusions))
        .map(|it| it.hwnd)
        .collect()
}

/// Re-applies the active auto-tiling layout on monitor `mon` (no-op in Floating mode or fullscreen).
pub fn retile_monitor(mon: isize) {
    let Some(screen) = winmove::screens().into_iter().find(|s| s.handle == mon) else { return };
    if crate::dock::fullscreen::on_monitor(screen.rect) {
        return;
    }
    let desktop = crate::vdesktop::active_index();
    let key = WorkspaceKey { monitor: mon, desktop };

    let (enabled, mode, exclusions) = {
        let e = engine().lock();
        if e.applying {
            return;
        }
        (e.cfg.enabled, e.mgr.mode(key), e.cfg.exclusions.clone())
    };
    if !enabled || !mode.is_auto() {
        return;
    }
    let visible = visible_tileable_on_monitor(mon, &exclusions);
    let placements = {
        let mut e = engine().lock();
        e.applying = true;
        e.mgr.prune_dead(is_alive);
        e.mgr.sync_windows(key, &visible);
        e.mgr.compute_layout(key, to_tile_rect(screen.work))
    };
    for (h, rect) in placements {
        snap_window_to_rect(h, rect);
    }
    engine().lock().applying = false;
    update_active_border_for(crate::dock::foreground_root());
}

fn retile_all_auto_monitors() {
    for s in winmove::screens() {
        retile_monitor(s.handle);
    }
}

/// Returns the active tiling mode on `mon` for the current virtual desktop.
pub fn mode_for_monitor(mon: isize) -> TilingMode {
    let key = WorkspaceKey { monitor: mon, desktop: crate::vdesktop::active_index() };
    engine().lock().mgr.mode(key)
}

/// Returns the active tiling mode on the primary monitor (for the Dock pill badge).
pub fn active_mode_for_primary() -> TilingMode {
    let mon = winmove::screens().into_iter().find(|s| s.primary).map_or(0, |s| s.handle);
    mode_for_monitor(mon)
}

/// Cycles the tiling mode on `mon` (`Floating -> BSP -> Master-Stack -> Columns -> Monocle -> Floating`).
pub fn cycle_mode_for_monitor(mon: isize) -> TilingMode {
    let key = WorkspaceKey { monitor: mon, desktop: crate::vdesktop::active_index() };
    let next = {
        let mut e = engine().lock();
        e.mgr.cycle_mode(key)
    };
    bump();
    if next.is_auto() {
        retile_monitor(mon);
    } else {
        update_active_border_for(crate::dock::foreground_root());
    }
    next
}

/// Cycles the tiling mode on the monitor hosting the foreground window (or primary monitor).
pub fn cycle_mode_for_focused() -> TilingMode {
    let fg = crate::dock::foreground_root();
    let mon = monitor_of(fg).map_or(0, |s| s.handle);
    cycle_mode_for_monitor(mon)
}

/// Sets the tiling mode explicitly for `mon`.
pub fn set_mode_for_monitor(mon: isize, mode: TilingMode) {
    let key = WorkspaceKey { monitor: mon, desktop: crate::vdesktop::active_index() };
    engine().lock().mgr.set_mode(key, mode);
    bump();
    if mode.is_auto() {
        retile_monitor(mon);
    } else {
        update_active_border_for(crate::dock::foreground_root());
    }
}

/// Toggles Monocle focus-zoom mode on the focused window's monitor (`Win+Alt+M`).
pub fn toggle_monocle_for_focused() -> TilingMode {
    let fg = crate::dock::foreground_root();
    let Some(screen) = monitor_of(fg) else { return TilingMode::Floating };
    let key = WorkspaceKey { monitor: screen.handle, desktop: crate::vdesktop::active_index() };
    let next = {
        let mut e = engine().lock();
        e.mgr.toggle_monocle(key)
    };
    bump();
    if next.is_auto() {
        retile_monitor(screen.handle);
        if fg != 0 && is_alive(fg) && !is_shell_window(fg) {
            crate::window::bring_to_front_quietly(fg);
        }
    } else {
        update_active_border_for(fg);
    }
    next
}

/// Toggles explicit floating state on the foreground window (`Win+Alt+F`).
pub fn toggle_float_focused() -> bool {
    let fg = crate::dock::foreground_root();
    if fg == 0 || is_shell_window(fg) || !is_alive(fg) {
        return false;
    }
    let now_floating = engine().lock().mgr.toggle_float(fg);
    bump();
    if let Some(screen) = monitor_of(fg) {
        retile_monitor(screen.handle);
    }
    update_active_border_for(fg);
    now_floating
}

fn current_placements_for(fg: isize) -> Option<(Screen, WorkspaceKey, Vec<(isize, TileRect)>)> {
    let screen = monitor_of(fg)?;
    let key = WorkspaceKey { monitor: screen.handle, desktop: crate::vdesktop::active_index() };
    let (mode, exclusions) = {
        let e = engine().lock();
        (e.mgr.mode(key), e.cfg.exclusions.clone())
    };
    if mode.is_auto() {
        let visible = visible_tileable_on_monitor(screen.handle, &exclusions);
        let placements = {
            let mut e = engine().lock();
            e.mgr.sync_windows(key, &visible);
            e.mgr.compute_layout(key, to_tile_rect(screen.work))
        };
        Some((screen, key, placements))
    } else {
        // Even in Floating mode, directional focus works across real window rectangles on this monitor!
        let listing = crate::switcher::list(ComRoute::OwnThread, Options::default());
        let mut placements = Vec::new();
        for it in listing.items {
            if it.monitor != screen.handle || !is_alive(it.hwnd) {
                continue;
            }
            let mut r = RECT::default();
            if unsafe { GetWindowRect(hwnd_of(it.hwnd), &mut r) }.is_ok() {
                placements.push((it.hwnd, TileRect::new(r.left, r.top, r.right, r.bottom)));
            }
        }
        Some((screen, key, placements))
    }
}

/// Moves focus to the nearest window in `dir` (`Win+Alt+Arrows` / optional `HJKL`).
pub fn focus_dir(dir: Direction) -> bool {
    let fg = crate::dock::foreground_root();
    let Some((_, _, placements)) = current_placements_for(fg) else { return false };
    let Some(target) = find_neighbor(&placements, fg, dir) else { return false };
    crate::window::bring_to_front_quietly(target);
    update_active_border_for(target);
    true
}

/// Swaps the focused tiled window with its neighbor in `dir` (`Win+Alt+Shift+Arrows` / optional `HJKL`).
pub fn swap_dir(dir: Direction) -> bool {
    let fg = crate::dock::foreground_root();
    let Some((screen, key, placements)) = current_placements_for(fg) else { return false };
    let Some(target) = find_neighbor(&placements, fg, dir) else { return false };
    let swapped = engine().lock().mgr.swap_windows(key, fg, target);
    if swapped {
        retile_monitor(screen.handle);
        crate::window::bring_to_front_quietly(fg);
        bump();
    }
    swapped
}

/// Resizes the active monitor's primary split ratio (`Win+Alt+Plus` / `Win+Alt+Minus`).
pub fn resize_focused(delta: f32) {
    let fg = crate::dock::foreground_root();
    let Some(screen) = monitor_of(fg) else { return };
    let key = WorkspaceKey { monitor: screen.handle, desktop: crate::vdesktop::active_index() };
    engine().lock().mgr.resize(key, delta);
    retile_monitor(screen.handle);
    bump();
}

/// Snaps `target_hwnd` (or foreground if 0) to normalized zone `zone` on its monitor.
/// Returns `(hwnd, snapped_rect, work_rect)` for optional Snap Assist.
pub fn snap_to_zone(target_hwnd: isize, zone: ZoneRect) -> Option<(isize, TileRect, TileRect)> {
    let h = if target_hwnd != 0 { target_hwnd } else { crate::dock::foreground_root() };
    if h == 0 || !is_alive(h) || is_shell_window(h) {
        return None;
    }
    let screen = monitor_of(h)?;
    let gap = engine().lock().cfg.gap;
    let work = to_tile_rect(screen.work);
    let rect = zone.to_pixel_rect(work, gap, gap);
    if snap_window_to_rect(h, rect) {
        crate::window::bring_to_front_quietly(h);
        Some((h, rect, work))
    } else {
        None
    }
}

/// Returns the user's current custom FancyZones-style zones.
pub fn custom_zones() -> Vec<ZoneRect> {
    engine().lock().cfg.custom_zones.clone()
}

/// Updates custom zones live (called from the Visual Zone Editor and Settings sync).
pub fn set_custom_zones(zones: Vec<ZoneRect>) {
    let mut e = engine().lock();
    let z = if zones.is_empty() { default_custom_zones() } else { zones };
    e.cfg.custom_zones = z.clone();
    e.mgr.custom_zones = z;
    bump();
}

/// Re-tiles active monitors after a Virtual Desktop switch.
pub fn on_desktop_changed() {
    if !engine().lock().cfg.enabled {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(40));
        retile_all_auto_monitors();
        update_active_border_for(crate::dock::foreground_root());
    });
}

fn poll_shift_drag() {
    let drag_h = DRAG_HWND.load(Ordering::Relaxed);
    if drag_h == 0 || !is_alive(drag_h) {
        clear_drag_overlay();
        return;
    }
    let shift_down = unsafe { GetAsyncKeyState(VK_SHIFT_I32) } < 0;
    if !shift_down {
        clear_drag_overlay();
        return;
    }
    let Some((screen, cx, cy)) = screen_at_cursor() else {
        clear_drag_overlay();
        return;
    };
    let (zones, gap) = {
        let e = engine().lock();
        if !e.cfg.enabled || !e.cfg.shift_drag {
            drop(e);
            clear_drag_overlay();
            return;
        }
        (e.cfg.custom_zones.clone(), e.cfg.gap)
    };
    let work = to_tile_rect(screen.work);
    let hovered = hit_zone(&zones, work, gap, gap, cx, cy);
    let scale = crate::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let next = DragOverlayState { hwnd: drag_h, monitor: screen.handle, work, scale, zones, hovered, gap };
    let changed = {
        let mut e = engine().lock();
        if e.drag_overlay.as_ref() != Some(&next) {
            e.drag_overlay = Some(next);
            true
        } else {
            false
        }
    };
    if changed {
        notify_drag_listener();
    }
}

fn clear_drag_overlay() {
    let had = engine().lock().drag_overlay.take().is_some();
    if had {
        notify_drag_listener();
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
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            update_active_border_for(raw);
        }
        EVENT_SYSTEM_MOVESIZESTART => {
            let (enabled, shift_drag, exclusions) = {
                let e = engine().lock();
                (e.cfg.enabled, e.cfg.shift_drag, e.cfg.exclusions.clone())
            };
            if enabled && shift_drag && is_tileable_hwnd(raw, &exclusions) {
                DRAG_HWND.store(raw, Ordering::SeqCst);
                if !DRAG_TIMER_ACTIVE.swap(true, Ordering::SeqCst) {
                    unsafe {
                        let _ = SetTimer(None, DRAG_TIMER_ID, DRAG_POLL_MS, None);
                    }
                }
            }
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            let drag_h = DRAG_HWND.swap(0, Ordering::SeqCst);
            if DRAG_TIMER_ACTIVE.swap(false, Ordering::SeqCst) {
                unsafe {
                    let _ = KillTimer(None, DRAG_TIMER_ID);
                }
            }
            let drop_target = { engine().lock().drag_overlay.take() };
            if drop_target.is_some() {
                notify_drag_listener();
            }
            if let Some(ov) = drop_target {
                if let Some(idx) = ov.hovered {
                    if let Some(zone) = ov.zones.get(idx).copied() {
                        let rect = zone.to_pixel_rect(ov.work, ov.gap, ov.gap);
                        let target = if drag_h != 0 { drag_h } else { raw };
                        snap_window_to_rect(target, rect);
                        return;
                    }
                }
            }
            if let Some(s) = monitor_of(raw) {
                retile_monitor(s.handle);
            }
        }
        EVENT_OBJECT_SHOW
        | EVENT_OBJECT_DESTROY
        | EVENT_SYSTEM_MINIMIZESTART
        | EVENT_SYSTEM_MINIMIZEEND => {
            if let Some(s) = monitor_of(raw) {
                let key = WorkspaceKey { monitor: s.handle, desktop: crate::vdesktop::active_index() };
                if engine().lock().mgr.mode(key).is_auto() {
                    retile_monitor(s.handle);
                }
            }
        }
        _ => {}
    }
}

fn start_hook_thread() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = std::thread::Builder::new().name("rf-tiling".into()).spawn(|| {
        let tid = unsafe { GetCurrentThreadId() };
        THREAD_ID.store(tid, Ordering::SeqCst);

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = [
            unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND, None, Some(winevent_proc), 0, 0, flags) },
        ];

        retile_all_auto_monitors();
        update_active_border_for(crate::dock::foreground_root());

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.message == WM_TIMER && DRAG_HWND.load(Ordering::Relaxed) != 0 {
                poll_shift_drag();
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if DRAG_TIMER_ACTIVE.swap(false, Ordering::SeqCst) {
            unsafe {
                let _ = KillTimer(None, DRAG_TIMER_ID);
            }
        }
        for hook in hooks {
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
        engine().lock().thread = Some(h);
    } else {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn stop_hook_thread() {
    let tid = THREAD_ID.load(Ordering::SeqCst);
    let join = engine().lock().thread.take();
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(j) = join {
        let _ = j.join();
    }
}

/// Synchronizes the Tiling Manager with Settings. Non-blocking.
pub fn sync(enabled: bool, default_mode: TilingMode, gap: i32, active_border: bool, shift_drag: bool, raw_exclusions: &str, raw_zones: &str) {
    let mut exclusions = parse_exclusions(raw_exclusions);
    if raw_exclusions.trim().is_empty() {
        exclusions = DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect();
    }
    let custom_zones = parse_zones(raw_zones);
    let next_cfg = Config {
        enabled,
        default_mode,
        gap: gap.clamp(0, 48),
        active_border,
        shift_drag,
        exclusions,
        custom_zones,
    };

    let changed = {
        let mut e = engine().lock();
        let changed = e.cfg != next_cfg;
        e.cfg = next_cfg.clone();
        e.mgr.default_mode = next_cfg.default_mode;
        e.mgr.inner_gap = next_cfg.gap;
        e.mgr.outer_gap = next_cfg.gap;
        e.mgr.custom_zones = next_cfg.custom_zones;
        changed
    };
    if !changed && (enabled == RUNNING.load(Ordering::Relaxed)) {
        return;
    }
    bump();
    if !enabled {
        clear_drag_overlay();
        stop_hook_thread();
        crate::winborders::set_active_override(None);
    } else if !RUNNING.load(Ordering::Relaxed) {
        start_hook_thread();
    } else {
        std::thread::spawn(|| {
            retile_all_auto_monitors();
            update_active_border_for(crate::dock::foreground_root());
        });
    }
}

/// Clean shutdown called on shell host exit or panic.
pub fn shutdown() {
    clear_drag_overlay();
    stop_hook_thread();
    crate::winborders::set_active_override(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tileable_style_skips_dialogs_toolwindows_and_excluded_apps() {
        let excl = parse_exclusions("Taskmgr.exe, SnippingTool.exe");
        let app_style = WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0;
        assert!(is_tileable_style(app_style, 0, false, Some("notepad.exe"), &excl));
        assert!(!is_tileable_style(app_style, 0, true, Some("notepad.exe"), &excl));
        assert!(!is_tileable_style(app_style, WS_EX_TOOLWINDOW.0, false, Some("notepad.exe"), &excl));
        assert!(!is_tileable_style(WS_CAPTION.0, 0, false, Some("dialog.exe"), &excl), "fixed-size dialogs must float");
        assert!(!is_tileable_style(app_style, 0, false, Some("Taskmgr.exe"), &excl));
    }
}
