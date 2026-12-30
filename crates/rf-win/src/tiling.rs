//! Win32 event-driven Hybrid Window Tiling, Shift-Drag Zones & Maximize-Hover Snap Layouts engine (`rf-win`).
//!
//! Pure Rust, zero DLL injection:
//! - Uses `SetWinEventHook` (`EVENT_OBJECT_SHOW`, `EVENT_OBJECT_DESTROY`, `EVENT_OBJECT_UNCLOAKED`,
//!   `EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_MINIMIZESTART/END`, `EVENT_SYSTEM_MOVESIZESTART/END`)
//!   to maintain auto-tiled workspaces (`BSP`, `MasterStack`, `Columns`, `Monocle`) per `(monitor, desktop)`.
//! - Catches newly launched windows (including `Win+E` RustyFiles, Electron, Chromium, and UWP apps)
//!   on BOTH `SHOW`/`UNCLOAKED` and first `FOREGROUND`, running an atomic `BeginDeferWindowPos` batch
//!   plus a single coalesced settle pass so apps restoring saved bounds never escape BSP tiling.
//! - Replaces Windows 11's dark-grey Maximize-button Snap Layouts flyout (`EnableSnapAssistFlyout` /
//!   `EnableSnapBar`) with RustyFiles' own HyperGlass Snap Layouts flyout anchored beneath `HTMAXBUTTON`
//!   (and cleanly restores Windows' original registry values if disabled or on shell shutdown).
//! - Coordinates focused-window accent borders cleanly with `crate::winborders::set_active_override`.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rf_core::tiling::{
    Direction, SnapPreset, TileRect, TilingManager, TilingMode, WorkspaceKey, ZoneRect,
    default_custom_zones, find_neighbor, hit_zone, parse_zones, snap_assist_remaining_rect,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{RDW_ALLCHILDREN, RDW_FRAME, RDW_INVALIDATE, RedrawWindow};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_CLOAKED, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE,
    EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZESTART, GA_ROOT,
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor, GetClassNameW, GetCursorPos, GetMessageW,
    GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HTMAXBUTTON, IsIconic,
    IsWindow, IsWindowVisible, IsZoomed, KillTimer, MSG, OBJID_WINDOW, PostThreadMessageW,
    SMTO_ABORTIFHUNG, SPI_GETDOCKMOVING, SPI_GETDRAGFROMMAXIMIZE, SPI_GETWINARRANGING,
    SPI_SETDOCKMOVING, SPI_SETDRAGFROMMAXIMIZE, SPI_SETWINARRANGING, SPIF_UPDATEINIFILE,
    SW_MAXIMIZE, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOCOPYBITS,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SYSTEM_PARAMETERS_INFO_ACTION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SendMessageTimeoutW, SetTimer, SetWindowPos, ShowWindow,
    SystemParametersInfoW, TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WM_NCHITTEST, WM_QUIT, WM_TIMER, WS_CAPTION, WS_CHILD, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_MAXIMIZEBOX, WS_THICKFRAME, WindowFromPoint,
};

use crate::dock::layout::Rect;
use crate::dock::winmove::{self, Screen};
use crate::switcher::{ComRoute, Options, is_shell_window};

/// Default excluded `.exe` names that should never be force-tiled.
pub const DEFAULT_EXCLUDED: &[&str] = &["Taskmgr.exe", "SnippingTool.exe"];

/// Built-in Windows shell host executables that should never enter auto-tiling layouts.
const SYSTEM_SHELL_HOSTS: &[&str] = &[
    "ShellAppRuntime.exe",
    "TextInputHost.exe",
    "SearchHost.exe",
    "StartMenuExperienceHost.exe",
    "LockApp.exe",
    "ShellExperienceHost.exe",
];

const VK_SHIFT_I32: i32 = 0x10;
const DRAG_POLL_MS: u32 = 25;
const HOVER_POLL_MS: u32 = 100;
const MAX_HOVER_SUPPRESS_MS: u64 = 110;
const MAX_HOVER_DWELL_MS: u64 = 320;
const EXPLORER_ADV_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";

/// Live configuration mirrored from Settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub enabled: bool,
    pub default_mode: TilingMode,
    pub gap: i32,
    pub active_border: bool,
    pub shift_drag: bool,
    pub replace_windows_snap_layouts: bool,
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
            replace_windows_snap_layouts: true,
            exclusions: DEFAULT_EXCLUDED.iter().map(|s| s.to_string()).collect(),
            custom_zones: default_custom_zones(),
        }
    }
}

/// Geometry & hover state of the Windows 11-style compact HyperGlass Top Snap Bar shown when
/// dragging a window to the top screen edge.
#[derive(Clone, Debug, PartialEq)]
pub struct TopSnapBarState {
    /// Physical screen rect of the centered top pill bar.
    pub bar_rect: TileRect,
    /// Six preset layouts shown side-by-side inside the bar.
    pub presets: Vec<Vec<ZoneRect>>,
    /// Currently hovered `(preset_index, zone_index)` inside the bar.
    pub hovered_tile: Option<(usize, usize)>,
}

/// Live snapshot for the Shift-drag / edge-drag / Top Snap Bar transparent HyperGlass overlay.
#[derive(Clone, Debug, PartialEq)]
pub struct DragOverlayState {
    pub hwnd: isize,
    pub monitor: isize,
    pub work: TileRect,
    pub scale: f32,
    pub zones: Vec<ZoneRect>,
    pub hovered: Option<usize>,
    pub gap: i32,
    /// When `Some`, renders the compact HyperGlass Top Snap Bar pill at top-center (and `zones`
    /// holds the single full-screen drop preview for the hovered tile, if any).
    pub top_bar: Option<TopSnapBarState>,
}

/// Request sent to `rf-app::tiling` to open Snap Assist after a drag-drop half snap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapAssistRequest {
    pub exclude_hwnd: isize,
    pub remaining: TileRect,
    pub monitor: isize,
}

/// Request sent to `rf-app::tiling` when hovering a window's Maximize button (`HTMAXBUTTON`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapFlyoutRequest {
    pub target_hwnd: isize,
    pub anchor_x: i32,
    pub anchor_y: i32,
    pub monitor: isize,
    pub from_hover: bool,
}

#[derive(Default)]
struct SavedWindowsSnapReg {
    saved: bool,
    flyout: Option<u32>,
    bar: Option<u32>,
    snap_assist: Option<u32>,
    win_arranging: Option<bool>,
    drag_from_max: Option<bool>,
    dock_moving: Option<bool>,
}

struct HoverTrack {
    hwnd: isize,
    since: Instant,
    fired: bool,
}

struct Engine {
    cfg: Config,
    mgr: TilingManager,
    drag_overlay: Option<DragOverlayState>,
    drag_listener: Option<Arc<dyn Fn() + Send + Sync>>,
    top_edge_latched: bool,
    flyout_request: Option<SnapFlyoutRequest>,
    flyout_listener: Option<Arc<dyn Fn() + Send + Sync>>,
    assist_request: Option<SnapAssistRequest>,
    assist_listener: Option<Arc<dyn Fn() + Send + Sync>>,
    hover: Option<HoverTrack>,
    /// True only while dwelling specifically on `HTMAXBUTTON` so a pre-existing `ShellAppRuntime`
    /// (started before `EnableSnapAssistFlyout=0`) cannot pop Windows' grey Snap Flyout over ours,
    /// without ever interfering with dragging maximized windows from `HTCAPTION`.
    hover_winarr_suppressed: bool,
    saved_reg: SavedWindowsSnapReg,
    thread: Option<JoinHandle<()>>,
    applying: bool,
}

static ENGINE: OnceLock<Mutex<Engine>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static REV: AtomicU64 = AtomicU64::new(1);
static RETILE_SEQ: AtomicU64 = AtomicU64::new(1);
static DRAG_HWND: AtomicIsize = AtomicIsize::new(0);
static DRAG_START_MON: AtomicIsize = AtomicIsize::new(0);
static DRAG_TIMER_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static HOVER_TIMER_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn engine() -> &'static Mutex<Engine> {
    ENGINE.get_or_init(|| {
        let cfg = Config::default();
        let mgr = TilingManager::new(cfg.default_mode, cfg.gap, cfg.gap);
        Mutex::new(Engine {
            cfg,
            mgr,
            drag_overlay: None,
            drag_listener: None,
            top_edge_latched: false,
            flyout_request: None,
            flyout_listener: None,
            assist_request: None,
            assist_listener: None,
            hover: None,
            hover_winarr_suppressed: false,
            saved_reg: SavedWindowsSnapReg::default(),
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

/// Registers a wake callback notified when hovering a Maximize button triggers Snap Layouts.
pub fn set_flyout_listener(cb: Arc<dyn Fn() + Send + Sync>) {
    engine().lock().flyout_listener = Some(cb);
}

pub fn take_flyout_request() -> Option<SnapFlyoutRequest> {
    engine().lock().flyout_request.take()
}

/// Registers a wake callback notified when dropping a window into a half zone should open Snap Assist.
pub fn set_assist_listener(cb: Arc<dyn Fn() + Send + Sync>) {
    engine().lock().assist_listener = Some(cb);
}

pub fn take_assist_request() -> Option<SnapAssistRequest> {
    engine().lock().assist_request.take()
}

/// Current Shift-drag drop-zone overlay state (`None` when not dragging in a zone).
pub fn drag_overlay_state() -> Option<DragOverlayState> {
    engine().lock().drag_overlay.clone()
}

fn get_spi_bool(action: SYSTEM_PARAMETERS_INFO_ACTION) -> Option<bool> {
    let mut val: i32 = 0;
    let ok = unsafe {
        SystemParametersInfoW(
            action,
            0,
            Some(&mut val as *mut i32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok().then_some(val != 0)
}

/// Sets a boolean window-arrangement SPI parameter (`SPI_SETWINARRANGING`, `SPI_SETDRAGFROMMAXIMIZE`,
/// `SPI_SETDOCKMOVING` all read their boolean from `uiParam`, not `pvParam`).
fn set_spi_bool(action: SYSTEM_PARAMETERS_INFO_ACTION, on: bool) {
    // Only update when the live system value actually differs, and never pass `SPIF_SENDCHANGE`
    // here: a synchronous `WM_SETTINGCHANGE` broadcast stalls for ~1.3 s per call when any Windows
    // shell host is suspended, freezing the shell host UI thread and tripping `winkey::service`'s
    // 3 s stall watchdog (which drops the keyboard hook for 5 minutes).
    if get_spi_bool(action) == Some(on) {
        return;
    }
    unsafe {
        let _ = SystemParametersInfoW(
            action,
            u32::from(on),
            None,
            SPIF_UPDATEINIFILE,
        );
    }
}

/// Sets a boolean window-arrangement SPI parameter in memory only (no `SPIF_UPDATEINIFILE` disk
/// write or synchronous broadcast) for transient `HTMAXBUTTON` hover suppression.
fn set_spi_bool_volatile(action: SYSTEM_PARAMETERS_INFO_ACTION, on: bool) {
    if get_spi_bool(action) == Some(on) {
        return;
    }
    unsafe {
        let _ = SystemParametersInfoW(action, u32::from(on), None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

fn set_hover_winarr_suppressed(suppress: bool) {
    let changed = {
        let mut e = engine().lock();
        if e.hover_winarr_suppressed == suppress {
            false
        } else {
            e.hover_winarr_suppressed = suppress;
            true
        }
    };
    if changed {
        set_spi_bool_volatile(SPI_SETWINARRANGING, !suppress);
    }
}

/// Suppresses or restores Windows 11's built-in grey Maximize-hover Snap Layouts flyout & top
/// Snap Bar while keeping `SPI_SETWINARRANGING = 1` and `SPI_SETDRAGFROMMAXIMIZE = 1` so users
/// can always drag maximized windows down from their title bar smoothly.
///
/// Runs registry + `SystemParametersInfoW` writes strictly on state transitions and off the UI
/// thread when called from [`sync`] so the UI thread never blocks on registry or SPI calls.
fn sync_windows_snap_registry(replace: bool, synchronous: bool) {
    let work: Option<Box<dyn FnOnce() + Send>> = {
        let mut e = engine().lock();
        if replace {
            if e.saved_reg.saved {
                // Already applied for this session: skip redundant registry + SPI writes on every
                // `keylayer::apply` / settings reload.
                return;
            }
            if let Ok(key) = windows_registry::CURRENT_USER.open(EXPLORER_ADV_KEY) {
                e.saved_reg.flyout = key.get_u32("EnableSnapAssistFlyout").ok();
                e.saved_reg.bar = key.get_u32("EnableSnapBar").ok();
                e.saved_reg.snap_assist = key.get_u32("SnapAssist").ok();
            }
            e.saved_reg.win_arranging = get_spi_bool(SPI_GETWINARRANGING);
            e.saved_reg.drag_from_max = get_spi_bool(SPI_GETDRAGFROMMAXIMIZE);
            e.saved_reg.dock_moving = get_spi_bool(SPI_GETDOCKMOVING);
            e.saved_reg.saved = true;
            Some(Box::new(move || {
                if let Ok(key) = windows_registry::CURRENT_USER.create(EXPLORER_ADV_KEY) {
                    let _ = key.set_u32("EnableSnapAssistFlyout", 0);
                    let _ = key.set_u32("EnableSnapBar", 0);
                    let _ = key.set_u32("SnapAssist", 0);
                }
                // Keep master window arrangement + drag-from-maximize ON so dragging maximized
                // windows by their title bar always works; disable only Windows' own edge/top
                // docking (`DOCKMOVING=0`) so Windows' grey Snap Bar / Aero edge ghost never
                // overlaps RustyFiles' HyperGlass snap UI.
                set_spi_bool(SPI_SETWINARRANGING, true);
                set_spi_bool(SPI_SETDRAGFROMMAXIMIZE, true);
                set_spi_bool(SPI_SETDOCKMOVING, false);
            }))
        } else if e.saved_reg.saved {
            let prev = std::mem::take(&mut e.saved_reg);
            Some(Box::new(move || {
                if let Ok(key) = windows_registry::CURRENT_USER.create(EXPLORER_ADV_KEY) {
                    match prev.flyout {
                        Some(v) => { let _ = key.set_u32("EnableSnapAssistFlyout", v); }
                        None => { let _ = key.remove_value("EnableSnapAssistFlyout"); }
                    }
                    match prev.bar {
                        Some(v) => { let _ = key.set_u32("EnableSnapBar", v); }
                        None => { let _ = key.remove_value("EnableSnapBar"); }
                    }
                    match prev.snap_assist {
                        Some(v) => { let _ = key.set_u32("SnapAssist", v); }
                        None => { let _ = key.remove_value("SnapAssist"); }
                    }
                }
                set_spi_bool(SPI_SETWINARRANGING, prev.win_arranging.unwrap_or(true));
                set_spi_bool(SPI_SETDRAGFROMMAXIMIZE, prev.drag_from_max.unwrap_or(true));
                set_spi_bool(SPI_SETDOCKMOVING, prev.dock_moving.unwrap_or(true));
            }))
        } else {
            None
        }
    };
    if let Some(job) = work {
        if synchronous {
            job();
        } else {
            let _ = std::thread::Builder::new().name("rf-tiling-spi".into()).spawn(job);
        }
    }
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
    if style & WS_CHILD.0 != 0 || ex_style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
        return false;
    }
    if style & WS_THICKFRAME.0 == 0 || (style & (WS_CAPTION.0 | WS_MAXIMIZEBOX.0) == 0) {
        return false;
    }
    if let Some(name) = exe {
        if SYSTEM_SHELL_HOSTS.iter().any(|h| h.eq_ignore_ascii_case(name)) {
            return false;
        }
        let lower = name.to_ascii_lowercase();
        if exclusions.iter().any(|ex| ex.eq_ignore_ascii_case(&lower)) {
            return false;
        }
    }
    true
}

fn is_cloaked_hwnd(h: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let ok = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    };
    ok && cloaked != 0
}

fn is_tileable_hwnd(raw: isize, exclusions: &[String]) -> bool {
    if raw == 0 || !is_alive(raw) {
        return false;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() || is_cloaked_hwnd(h) {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    // Skip owned transient dialogs / popups (Save As, Open, sub-modals) unless marked WS_EX_APPWINDOW.
    let has_owner = unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| !o.0.is_null());
    if has_owner && ex_style & WS_EX_APPWINDOW.0 == 0 {
        return false;
    }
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
    if !ok || ext_r.right <= ext_r.left || ext_r.bottom <= ext_r.top {
        return (0, 0, 0, 0);
    }
    // Reject uninitialized / stale DWM bounds that lie outside the current window rect (happens on
    // brand-new Win+E windows before DWM finishes composing frame 1, which would otherwise clamp
    // `mr`/`mb` to +24px and oversize the window past its BSP cell).
    if ext_r.left < win_r.left - 2
        || ext_r.right > win_r.right + 2
        || ext_r.top < win_r.top - 2
        || ext_r.bottom > win_r.bottom + 2
    {
        return (0, 0, 0, 0);
    }
    let ml = (ext_r.left - win_r.left).clamp(0, 24);
    let mt = (ext_r.top - win_r.top).clamp(0, 24);
    let mr = (win_r.right - ext_r.right).clamp(0, 24);
    let mb = (win_r.bottom - ext_r.bottom).clamp(0, 24);
    (ml, mt, mr, mb)
}

/// True when `h` belongs to a Chromium / Electron top-level window (`Chrome_WidgetWin_*`) whose
/// DirectComposition surface can stay offset after cross-process maximize or leftward resize.
pub(crate) fn is_chromium_window(h: HWND) -> bool {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
    let name = String::from_utf16_lossy(&buf[..n]);
    is_chromium_class_name(&name)
}

fn is_chromium_class_name(name: &str) -> bool {
    name.starts_with("Chrome_WidgetWin_")
}

/// Restores a maximized or minimized window and polls up to `160 ms` until `!IsZoomed && !IsIconic`
/// (handling the minimized-from-maximized two-step restore too) so cross-process `SetWindowPos`
/// never fires while `WS_MAXIMIZE` is still active on a busy Chromium/Electron window.
pub(crate) fn restore_and_wait_unmaximized(h: HWND) -> bool {
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return false;
    }
    let was_iconic = unsafe { IsIconic(h) }.as_bool();
    let was_zoomed = unsafe { IsZoomed(h) }.as_bool();
    if !was_iconic && !was_zoomed {
        return false;
    }
    unsafe {
        let _ = ShowWindow(h, SW_RESTORE);
    }
    let deadline = Instant::now() + Duration::from_millis(160);
    let mut second_restore_sent = false;
    while Instant::now() < deadline {
        if !unsafe { IsWindow(Some(h)) }.as_bool() {
            return true;
        }
        let iconic = unsafe { IsIconic(h) }.as_bool();
        let zoomed = unsafe { IsZoomed(h) }.as_bool();
        if !iconic && !zoomed {
            // Brief settle so DWM refreshes normal extended-frame margins after WS_MAXIMIZE clears.
            std::thread::sleep(Duration::from_millis(10));
            return true;
        }
        if !iconic && zoomed && was_iconic && !second_restore_sent {
            second_restore_sent = true;
            unsafe {
                let _ = ShowWindow(h, SW_RESTORE);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Schedules a one-shot frame/swapchain commit on a Chromium window after a maximize or
/// leftward/widening placement so DirectComposition commits aligned at `(0, 0)` with zero blank
/// `#202020` left/right gutter. For non-maximized windows, performs a 1px width round-trip so
/// `win32k` dispatches a genuine `WM_SIZE` (clearing `SWP_NOSIZE`), forcing Chromium's
/// `HWNDMessageHandler::OnWindowPosChanged -> ClientAreaSizeChanged()` to realign its GPU surface.
pub(crate) fn schedule_chromium_frame_settle(raw: isize) {
    if raw == 0 || !is_alive(raw) || !is_chromium_window(hwnd_of(raw)) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(65));
        if !is_alive(raw) {
            return;
        }
        let h = hwnd_of(raw);
        let zoomed = unsafe { IsZoomed(h) }.as_bool();
        let iconic = unsafe { IsIconic(h) }.as_bool();
        if iconic {
            return;
        }
        if !zoomed {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
                let w = r.right - r.left;
                let h_px = r.bottom - r.top;
                if w >= 200 && h_px >= 120 {
                    let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOCOPYBITS | SWP_FRAMECHANGED;
                    unsafe {
                        let _ = SetWindowPos(h, None, 0, 0, w - 1, h_px, flags);
                        let _ = SetWindowPos(h, None, 0, 0, w, h_px, flags);
                        let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
                    }
                    return;
                }
            }
        }
        unsafe {
            let _ = SetWindowPos(
                h,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE
                    | SWP_NOSIZE
                    | SWP_NOZORDER
                    | SWP_NOACTIVATE
                    | SWP_FRAMECHANGED
                    | SWP_NOCOPYBITS,
            );
            let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
        }
    });
}

/// Places a single already-unmaximized window cleanly onto `target`, discarding stale copied
/// surface bits (`SWP_NOCOPYBITS`) and forcing non-client frame recalculation (`SWP_FRAMECHANGED`)
/// so Chromium/Electron/GPUI apps repaint their entire client area with zero blank left gutter.
fn place_window_exact(raw: isize, target: TileRect, force_frame: bool) -> bool {
    if raw == 0 || !is_alive(raw) || is_shell_window(raw) {
        return false;
    }
    let h = hwnd_of(raw);
    // Never fire SetWindowPos onto a window that still has WS_MAXIMIZE set: doing so leaves
    // Chromium's DirectComposition surface offset inside the maximized frame.
    if unsafe { IsZoomed(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() {
        return false;
    }
    let (ml, mt, mr, mb) = dwm_frame_margins(h);
    let x = target.left - ml;
    let y = target.top - mt;
    let w = (target.width() + ml + mr).max(120);
    let h_px = (target.height() + mt + mb).max(80);
    let mut cur_r = RECT::default();
    let has_cur = unsafe { GetWindowRect(h, &mut cur_r) }.is_ok();
    if !force_frame
        && has_cur
        && (cur_r.left - x).abs() <= 1
        && (cur_r.top - y).abs() <= 1
        && ((cur_r.right - cur_r.left) - w).abs() <= 1
        && ((cur_r.bottom - cur_r.top) - h_px).abs() <= 1
    {
        return true;
    }
    let moved_left_or_grew = !has_cur || x < cur_r.left - 4 || w > (cur_r.right - cur_r.left) + 4;
    let ok = unsafe {
        SetWindowPos(
            h,
            None,
            x,
            y,
            w,
            h_px,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED | SWP_NOCOPYBITS,
        )
        .is_ok()
    };
    if ok {
        // Non-blocking invalidate (no RDW_UPDATENOW so a slow third-party app never stalls tiling).
        unsafe {
            let _ = RedrawWindow(Some(h), None, None, RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
        }
        if force_frame || moved_left_or_grew {
            schedule_chromium_frame_settle(raw);
        }
    }
    ok
}

/// Moves and resizes `raw` to exact visual rectangle `target`, compensating for Windows 11's
/// invisible DWM shadow margins so adjacent tiled windows have crisp, exact pixel gaps.
pub fn snap_window_to_rect(raw: isize, target: TileRect) -> bool {
    if raw == 0 || !is_alive(raw) || is_shell_window(raw) {
        return false;
    }
    let h = hwnd_of(raw);
    let was_zoomed = restore_and_wait_unmaximized(h);
    place_window_exact(raw, target, was_zoomed)
}

/// Applies a whole monitor's tiling layout cleanly per window with `SWP_NOCOPYBITS | SWP_FRAMECHANGED`
/// (avoiding cross-process `DeferWindowPos` which can drop `WM_NCCALCSIZE` and leave Chromium windows
/// half-painted with a `#202020` gutter on the left).
fn apply_placements_atomic(placements: &[(isize, TileRect)]) {
    if placements.is_empty() {
        return;
    }
    // Restore any maximized/minimized windows and wait cleanly until WS_MAXIMIZE clears before
    // querying DWM normal margins or issuing SetWindowPos.
    let mut restored_flags = Vec::with_capacity(placements.len());
    for &(raw, _) in placements {
        let was = if raw != 0 && is_alive(raw) {
            restore_and_wait_unmaximized(hwnd_of(raw))
        } else {
            false
        };
        restored_flags.push(was);
    }
    for (&(raw, target), &was) in placements.iter().zip(restored_flags.iter()) {
        place_window_exact(raw, target, was);
    }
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

/// Schedules an immediate retile plus one coalesced 110ms settle retile on `mon` so newly opened
/// windows (like `Win+E` RustyFiles, Brave, or Electron apps) snap immediately into BSP even if
/// the app restores its own saved window rect moments after `ShowWindow`.
pub fn schedule_retile(mon: isize) {
    let seq = RETILE_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    std::thread::spawn(move || {
        retile_monitor(mon);
        std::thread::sleep(Duration::from_millis(110));
        if RETILE_SEQ.load(Ordering::Acquire) == seq {
            retile_monitor(mon);
            std::thread::sleep(Duration::from_millis(170));
            if RETILE_SEQ.load(Ordering::Acquire) == seq {
                retile_monitor(mon);
            }
        }
    });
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
    apply_placements_atomic(&placements);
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

/// Returns true if auto-tiling is currently active on the monitor under the cursor or primary monitor.
pub fn is_auto_tiling_active_for_new_window() -> Option<isize> {
    let (screen, _, _) = screen_at_cursor()?;
    let enabled = engine().lock().cfg.enabled;
    if enabled && mode_for_monitor(screen.handle).is_auto() {
        Some(screen.handle)
    } else {
        None
    }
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
        std::thread::sleep(Duration::from_millis(45));
        retile_all_auto_monitors();
        update_active_border_for(crate::dock::foreground_root());
    });
}

/// Computes the compact Windows 11-style HyperGlass Top Snap Bar geometry and hit-tests `(cx, cy)`.
/// Shared by both the drag poller (`rf-win`) and the overlay renderer (`rf-app`). Pure.
pub fn compute_top_snap_bar(work: TileRect, scale: f32, custom_zones: &[ZoneRect], cx: i32, cy: i32) -> TopSnapBarState {
    let presets: Vec<Vec<ZoneRect>> = vec![
        SnapPreset::Halves.zones(),
        SnapPreset::WideLeft.zones(),
        SnapPreset::LeftAndStack.zones(),
        SnapPreset::ThreeColumns.zones(),
        SnapPreset::Quarters.zones(),
        if custom_zones.is_empty() { default_custom_zones() } else { custom_zones.to_vec() },
    ];
    let s = scale.max(1.0);
    let n = presets.len() as f32;
    let card_w = (88.0 * s).round() as i32;
    let card_h = (52.0 * s).round() as i32;
    let card_gap = (10.0 * s).round() as i32;
    let pad_x = (14.0 * s).round() as i32;
    let pad_y = (11.0 * s).round() as i32;
    let top_margin = (10.0 * s).round() as i32;

    let bar_w = (n as i32) * card_w + ((n as i32) - 1) * card_gap + 2 * pad_x;
    let bar_h = card_h + 2 * pad_y;
    let bar_l = work.left + (work.width() - bar_w) / 2;
    let bar_t = work.top + top_margin;
    let bar_rect = TileRect::from_xywh(bar_l, bar_t, bar_w, bar_h);

    let mut hovered_tile = None;
    for (pi, zones) in presets.iter().enumerate() {
        let cl = bar_l + pad_x + (pi as i32) * (card_w + card_gap);
        let ct = bar_t + pad_y;
        if cx < cl || cx > cl + card_w || cy < ct || cy > ct + card_h {
            continue;
        }
        let fx = (cx - cl) as f32 / (card_w.max(1) as f32);
        let fy = (cy - ct) as f32 / (card_h.max(1) as f32);
        for (zi, z) in zones.iter().enumerate() {
            if fx >= z.x && fx <= z.x + z.w && fy >= z.y && fy <= z.y + z.h {
                hovered_tile = Some((pi, zi));
                break;
            }
        }
        if hovered_tile.is_some() {
            break;
        }
    }
    TopSnapBarState { bar_rect, presets, hovered_tile }
}

fn poll_shift_drag() {
    let drag_h = DRAG_HWND.load(Ordering::Relaxed);
    if drag_h == 0 || !is_alive(drag_h) {
        clear_drag_overlay();
        return;
    }
    let Some((screen, cx, cy)) = screen_at_cursor() else {
        clear_drag_overlay();
        return;
    };
    let shift_down = unsafe { GetAsyncKeyState(VK_SHIFT_I32) } < 0;
    let work = to_tile_rect(screen.work);
    let scale = crate::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let at_top_edge = cy <= work.top + 12;
    let latch_limit = work.top + (132.0 * scale).round() as i32;
    let at_left_edge = cx <= work.left + 8;
    let at_right_edge = cx >= work.right - 8;

    let (enabled, shift_drag, replace_snap, custom_zones, gap, top_latched) = {
        let mut e = engine().lock();
        if at_top_edge && e.cfg.replace_windows_snap_layouts {
            e.top_edge_latched = true;
        } else if cy > latch_limit {
            e.top_edge_latched = false;
        }
        (
            e.cfg.enabled,
            e.cfg.shift_drag,
            e.cfg.replace_windows_snap_layouts,
            e.cfg.custom_zones.clone(),
            e.cfg.gap,
            e.top_edge_latched,
        )
    };
    if !enabled {
        clear_drag_overlay();
        return;
    }

    // Priority:
    // 1. Shift-drag -> full-screen HyperGlass Custom Zones.
    // 2. Top-edge drag -> Windows 11-style compact HyperGlass Top Snap Bar (all 6 layouts + live preview).
    // 3. Left/right screen edge drag -> native HyperGlass half/quarter snap preview.
    let (zones, hovered, top_bar) = if shift_drag && shift_down {
        let h = hit_zone(&custom_zones, work, gap, gap, cx, cy);
        (custom_zones, h, None)
    } else if replace_snap && top_latched {
        let bar = compute_top_snap_bar(work, scale, &custom_zones, cx, cy);
        let (z, h) = if let Some((pi, zi)) = bar.hovered_tile {
            if let Some(zone) = bar.presets.get(pi).and_then(|p| p.get(zi)).copied() {
                (vec![zone], Some(0))
            } else {
                (Vec::new(), None)
            }
        } else {
            (Vec::new(), None)
        };
        (z, h, Some(bar))
    } else if replace_snap && (at_left_edge || at_right_edge) {
        let corner_h = (work.height() / 5).max(80);
        let z = match (at_left_edge, cy <= work.top + corner_h, cy >= work.bottom - corner_h) {
            (true, true, _) => ZoneRect::new(0.0, 0.0, 0.5, 0.5),
            (true, _, true) => ZoneRect::new(0.0, 0.5, 0.5, 0.5),
            (true, _, _) => ZoneRect::new(0.0, 0.0, 0.5, 1.0),
            (false, true, _) => ZoneRect::new(0.5, 0.0, 0.5, 0.5),
            (false, _, true) => ZoneRect::new(0.5, 0.5, 0.5, 0.5),
            (false, _, _) => ZoneRect::new(0.5, 0.0, 0.5, 1.0),
        };
        (vec![z], Some(0), None)
    } else {
        clear_drag_overlay();
        return;
    };

    let next = DragOverlayState { hwnd: drag_h, monitor: screen.handle, work, scale, zones, hovered, gap, top_bar };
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

/// Lightweight Maximize-button hover detector replacing Windows 11's dark-grey Snap Layouts flyout.
/// Returns immediately in <2 µs whenever the cursor is outside the target window's top-right titlebar strip.
fn poll_maximize_hover() {
    if DRAG_HWND.load(Ordering::Relaxed) != 0 {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let (enabled, replace, exclusions) = {
        let e = engine().lock();
        (e.cfg.enabled, e.cfg.replace_windows_snap_layouts, e.cfg.exclusions.clone())
    };
    if !enabled || !replace {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err() {
        return;
    }
    // Check whichever visible top-level window is directly under the cursor (works on both focused
    // and unfocused windows, matching Windows 11's own Snap Layouts hover behavior).
    let raw_under = unsafe { WindowFromPoint(pt) };
    if raw_under.0.is_null() {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let root = unsafe { GetAncestor(raw_under, GA_ROOT) };
    let fg = if !root.0.is_null() { root.0 as isize } else { raw_under.0 as isize };
    if fg == 0 || is_shell_window(fg) || !is_tileable_hwnd(fg, &exclusions) {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let mut wr = RECT::default();
    if unsafe { GetWindowRect(hwnd_of(fg), &mut wr) }.is_err() {
        set_hover_winarr_suppressed(false);
        return;
    }
    // Fast bounding reject: only query WM_NCHITTEST if cursor is inside the top-right 200×64 px titlebar zone.
    if pt.x < wr.right - 200 || pt.x > wr.right || pt.y < wr.top || pt.y > wr.top + 64 {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let mut hit: usize = 0;
    let lparam = ((pt.y as u16 as usize) << 16) | (pt.x as u16 as usize);
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd_of(fg),
            WM_NCHITTEST,
            WPARAM(0),
            LPARAM(lparam as isize),
            SMTO_ABORTIFHUNG,
            15,
            Some(&mut hit),
        )
    };
    if ok.0 == 0 || hit as u32 != HTMAXBUTTON {
        engine().lock().hover = None;
        set_hover_winarr_suppressed(false);
        return;
    }
    let (should_suppress, listener) = {
        let mut e = engine().lock();
        let now = Instant::now();
        let tr = e.hover.get_or_insert(HoverTrack { hwnd: fg, since: now, fired: false });
        if tr.hwnd != fg {
            *tr = HoverTrack { hwnd: fg, since: now, fired: false };
            (false, None)
        } else {
            let elapsed = now.duration_since(tr.since);
            let sup = elapsed >= Duration::from_millis(MAX_HOVER_SUPPRESS_MS);
            if tr.fired || elapsed < Duration::from_millis(MAX_HOVER_DWELL_MS) {
                (sup, None)
            } else {
                tr.fired = true;
                let mon = crate::switcher::monitor_handle_of_window(fg);
                e.flyout_request = Some(SnapFlyoutRequest {
                    target_hwnd: fg,
                    anchor_x: pt.x,
                    anchor_y: wr.top + 42,
                    monitor: mon,
                    from_hover: true,
                });
                (true, e.flyout_listener.clone())
            }
        }
    };
    if should_suppress {
        set_hover_winarr_suppressed(true);
    }
    if let Some(cb) = listener {
        cb();
    }
}

fn clear_drag_overlay() {
    let had = {
        let mut e = engine().lock();
        e.top_edge_latched = false;
        e.drag_overlay.take().is_some()
    };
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
            // If a newly opened window (e.g. Win+E RustyFiles, Brave, Electron) became foreground on
            // an auto-tiling monitor and wasn't tracked yet, tile it immediately!
            let need_tile = if !is_shell_window(raw) {
                if let Some(s) = monitor_of(raw) {
                    let key = WorkspaceKey { monitor: s.handle, desktop: crate::vdesktop::active_index() };
                    let (auto, tracked, floating, excl) = {
                        let e = engine().lock();
                        (
                            e.cfg.enabled && e.mgr.mode(key).is_auto(),
                            e.mgr.has_window(key, raw),
                            e.mgr.is_floating(raw),
                            e.cfg.exclusions.clone(),
                        )
                    };
                    if auto && !tracked && !floating && is_tileable_hwnd(raw, &excl) {
                        Some(s.handle)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(mon) = need_tile {
                schedule_retile(mon);
            } else {
                update_active_border_for(raw);
            }
        }
        EVENT_SYSTEM_MOVESIZESTART => {
            set_hover_winarr_suppressed(false);
            let (enabled, shift_drag, replace_snap, exclusions) = {
                let e = engine().lock();
                (e.cfg.enabled, e.cfg.shift_drag, e.cfg.replace_windows_snap_layouts, e.cfg.exclusions.clone())
            };
            if enabled && (shift_drag || replace_snap) && is_tileable_hwnd(raw, &exclusions) {
                DRAG_HWND.store(raw, Ordering::SeqCst);
                DRAG_START_MON.store(monitor_of(raw).map_or(0, |s| s.handle), Ordering::SeqCst);
                if DRAG_TIMER_ID.load(Ordering::SeqCst) == 0 {
                    let tid = unsafe { SetTimer(None, 0, DRAG_POLL_MS, None) };
                    DRAG_TIMER_ID.store(tid, Ordering::SeqCst);
                }
            }
        }
        EVENT_SYSTEM_MOVESIZEEND => {
            let drag_h = DRAG_HWND.swap(0, Ordering::SeqCst);
            let start_mon = DRAG_START_MON.swap(0, Ordering::SeqCst);
            let dt = DRAG_TIMER_ID.swap(0, Ordering::SeqCst);
            if dt != 0 {
                unsafe {
                    let _ = KillTimer(None, dt);
                }
            }
            let drop_target = {
                let mut e = engine().lock();
                e.top_edge_latched = false;
                e.drag_overlay.take()
            };
            if drop_target.is_some() {
                notify_drag_listener();
            }
            let target = if drag_h != 0 { drag_h } else { raw };
            if let Some(ov) = drop_target {
                if let Some(idx) = ov.hovered {
                    if let Some(zone) = ov.zones.get(idx).copied() {
                        let rect = zone.to_pixel_rect(ov.work, ov.gap, ov.gap);
                        snap_window_to_rect(target, rect);
                        if start_mon != 0 && start_mon != ov.monitor && mode_for_monitor(start_mon).is_auto() {
                            schedule_retile(start_mon);
                        }
                        if let Some(rem) = snap_assist_remaining_rect(rect, ov.work) {
                            let cb = {
                                let mut e = engine().lock();
                                e.assist_request = Some(SnapAssistRequest {
                                    exclude_hwnd: target,
                                    remaining: rem,
                                    monitor: ov.monitor,
                                });
                                e.assist_listener.clone()
                            };
                            if let Some(f) = cb {
                                f();
                            }
                        }
                        return;
                    }
                }
                // Flicking a window to the very top edge and releasing outside Top Snap Bar tiles
                // maximizes it cleanly (replacing Windows' own top-edge maximize disabled by DOCKMOVING=0).
                if ov.top_bar.is_some() {
                    if let Some((_, _, cy)) = screen_at_cursor() {
                        if cy <= ov.work.top + 8 && target != 0 && is_alive(target) && !is_shell_window(target) {
                            unsafe {
                                let _ = ShowWindow(hwnd_of(target), SW_MAXIMIZE);
                            }
                            schedule_chromium_frame_settle(target);
                            if start_mon != 0 && start_mon != ov.monitor && mode_for_monitor(start_mon).is_auto() {
                                schedule_retile(start_mon);
                            }
                            return;
                        }
                    }
                }
            }
            if let Some(s) = monitor_of(raw) {
                let key = WorkspaceKey { monitor: s.handle, desktop: crate::vdesktop::active_index() };
                if start_mon != 0 && start_mon != s.handle && mode_for_monitor(start_mon).is_auto() {
                    schedule_retile(start_mon);
                }
                if engine().lock().mgr.mode(key).is_auto() {
                    // Drag-to-swap: if dropped over another tiled window's cell on the same monitor,
                    // swap them cleanly instead of bouncing back to the original slot.
                    if let Some((_, cx, cy)) = screen_at_cursor() {
                        let placements = engine().lock().mgr.compute_layout(key, to_tile_rect(s.work));
                        if let Some((other, _)) = placements.iter().copied().find(|&(h, r)| h != target && r.contains(cx, cy)) {
                            engine().lock().mgr.swap_windows(key, target, other);
                        }
                    }
                    schedule_retile(s.handle);
                }
            }
        }
        EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED | EVENT_SYSTEM_MINIMIZEEND => {
            if is_shell_window(raw) {
                return;
            }
            if let Some(s) = monitor_of(raw) {
                let key = WorkspaceKey { monitor: s.handle, desktop: crate::vdesktop::active_index() };
                let (auto, excl) = {
                    let e = engine().lock();
                    (e.cfg.enabled && e.mgr.mode(key).is_auto(), e.cfg.exclusions.clone())
                };
                if auto && is_tileable_hwnd(raw, &excl) {
                    schedule_retile(s.handle);
                }
            }
        }
        EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED | EVENT_OBJECT_DESTROY | EVENT_SYSTEM_MINIMIZESTART => {
            if is_shell_window(raw) {
                return;
            }
            if let Some(s) = monitor_of(raw) {
                let key = WorkspaceKey { monitor: s.handle, desktop: crate::vdesktop::active_index() };
                let should = {
                    let e = engine().lock();
                    e.cfg.enabled && e.mgr.mode(key).is_auto() && e.mgr.has_window(key, raw)
                };
                if should {
                    schedule_retile(s.handle);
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
            unsafe { SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND, None, Some(winevent_proc), 0, 0, flags) },
        ];
        let ht = unsafe { SetTimer(None, 0, HOVER_POLL_MS, None) };
        HOVER_TIMER_ID.store(ht, Ordering::SeqCst);

        retile_all_auto_monitors();
        update_active_border_for(crate::dock::foreground_root());

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            if msg.message == WM_TIMER {
                let dt = DRAG_TIMER_ID.load(Ordering::Relaxed);
                let ht_cur = HOVER_TIMER_ID.load(Ordering::Relaxed);
                if dt != 0 && msg.wParam.0 == dt && DRAG_HWND.load(Ordering::Relaxed) != 0 {
                    poll_shift_drag();
                    continue;
                }
                if ht_cur != 0 && msg.wParam.0 == ht_cur {
                    poll_maximize_hover();
                    continue;
                }
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        let ht_end = HOVER_TIMER_ID.swap(0, Ordering::SeqCst);
        if ht_end != 0 {
            unsafe {
                let _ = KillTimer(None, ht_end);
            }
        }
        let dt_end = DRAG_TIMER_ID.swap(0, Ordering::SeqCst);
        if dt_end != 0 {
            unsafe {
                let _ = KillTimer(None, dt_end);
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
#[allow(clippy::too_many_arguments)]
pub fn sync(
    enabled: bool,
    default_mode: TilingMode,
    gap: i32,
    active_border: bool,
    shift_drag: bool,
    replace_windows_snap_layouts: bool,
    raw_exclusions: &str,
    raw_zones: &str,
) {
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
        replace_windows_snap_layouts,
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
    sync_windows_snap_registry(enabled && replace_windows_snap_layouts, false);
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

/// Clean shutdown called on shell host exit or panic. Restores Windows' snap flyout registry keys cleanly.
pub fn shutdown() {
    set_hover_winarr_suppressed(false);
    clear_drag_overlay();
    stop_hook_thread();
    sync_windows_snap_registry(false, true);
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
        assert!(!is_tileable_style(app_style, WS_EX_NOACTIVATE.0, false, Some("notepad.exe"), &excl));
        assert!(!is_tileable_style(app_style, 0, false, Some("ShellAppRuntime.exe"), &excl));
        assert!(!is_tileable_style(WS_CAPTION.0, 0, false, Some("dialog.exe"), &excl), "fixed-size dialogs must float");
        assert!(!is_tileable_style(app_style, 0, false, Some("Taskmgr.exe"), &excl));
    }

    #[test]
    fn top_snap_bar_geometry_and_hit_testing_work_cleanly() {
        let work = TileRect::new(0, 0, 2560, 1400);
        let custom = default_custom_zones();
        let bar = compute_top_snap_bar(work, 1.0, &custom, 0, 0);
        assert_eq!(bar.presets.len(), 6);
        assert!(bar.bar_rect.left > 0 && bar.bar_rect.right < 2560);
        assert_eq!(bar.hovered_tile, None);
        // Hover left half of preset 0 (50/50)
        let left_tile_x = bar.bar_rect.left + 14 + 20;
        let left_tile_y = bar.bar_rect.top + 11 + 26;
        let hit0 = compute_top_snap_bar(work, 1.0, &custom, left_tile_x, left_tile_y);
        assert_eq!(hit0.hovered_tile, Some((0, 0)));
        // Hover right half of preset 0 (50/50)
        let right_tile_x = bar.bar_rect.left + 14 + 68;
        let hit1 = compute_top_snap_bar(work, 1.0, &custom, right_tile_x, left_tile_y);
        assert_eq!(hit1.hovered_tile, Some((0, 1)));
    }

    #[test]
    fn chromium_window_class_detection_matches_brave_and_chrome() {
        assert!(is_chromium_class_name("Chrome_WidgetWin_1"));
        assert!(is_chromium_class_name("Chrome_WidgetWin_0"));
        assert!(!is_chromium_class_name("RuneWindow"));
        assert!(!is_chromium_class_name("Zed::Window"));
    }
}
