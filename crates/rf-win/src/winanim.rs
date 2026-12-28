//! Pure-Rust GPU Window Animations event & snapshot engine (`rf-win`, `windows-animations` parity).
//!
//! Zero DLL injection, 0% idle CPU:
//! - Driven purely by `SetWinEventHook` (`EVENT_SYSTEM_MINIMIZESTART/END`, `EVENT_OBJECT_SHOW`,
//!   `EVENT_OBJECT_HIDE`, `EVENT_OBJECT_DESTROY`, `EVENT_SYSTEM_FOREGROUND`) plus direct hooks
//!   from `crate::vdesktop` for Workspace Slide transitions.
//! - Auto-pauses automatically when a fullscreen game or app is running on the target monitor.
//! - Keeps a tiny bounded LRU (max 4 recent top-level windows, downscaled <= 640px wide) so Close
//!   and Hide-to-Tray animations (ScaleFade, Square Shatter, Thanos Dissolve, Retro TV Off,
//!   Cyber Glitch, Pixel Melt) have real window pixels ready even after Windows destroys the HWND.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rf_core::tiling::TileRect;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC, SelectObject, SetStretchBltMode,
    StretchBlt, HALFTONE, SRCCOPY,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, GWL_EXSTYLE,
    GWL_STYLE, GetMessageW, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
    MSG, OBJID_WINDOW, PostThreadMessageW, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_QUIT, WS_CAPTION, WS_CHILD, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};

use crate::dock::winmove::{self, Screen};
use crate::switcher::is_shell_window;

const MAX_CACHED_WINDOWS: usize = 4;
const MAX_SNAP_WIDTH: i32 = 512;
const MIN_ANIM_WIN_W: i32 = 160;
const MIN_ANIM_WIN_H: i32 = 110;
const COOLDOWN_MS: u64 = 180;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnimKind {
    Minimize,
    Restore,
    Open,
    Close,
    WorkspaceLeft,
    WorkspaceRight,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MinimizeStyle {
    #[default]
    Genie,
    Scale,
    Slide,
    Swell,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OpenCloseStyle {
    #[default]
    ScaleFade,
    Slide,
    SquareShatter,
    ThanosDissolve,
    RetroTvOff,
    CyberGlitch,
    PixelMelt,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WorkspaceStyle {
    #[default]
    Slide,
    Fade,
    Off,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimConfig {
    pub enabled: bool,
    pub minimize: MinimizeStyle,
    pub open_close: OpenCloseStyle,
    pub workspace: WorkspaceStyle,
    /// Playback speed percentage (`50` = half speed / 2x slower, `100` = normal, `200` = 2x faster).
    pub speed_pct: u8,
    pub hide_to_tray: bool,
    pub pause_fullscreen: bool,
}

impl Default for AnimConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            minimize: MinimizeStyle::Genie,
            open_close: OpenCloseStyle::ScaleFade,
            workspace: WorkspaceStyle::Slide,
            speed_pct: 100,
            hide_to_tray: true,
            pause_fullscreen: true,
        }
    }
}

/// Captured BGRA8888 bitmap of a window (already top-down, alpha = 255).
#[derive(Clone, Debug)]
pub struct AnimSnapshot {
    pub width: u32,
    pub height: u32,
    /// Straight RGBA bytes ready for `image::RgbaImage` / GPUI `RenderImage`.
    pub rgba: Vec<u8>,
}

/// One queued window transition event consumed by `rf-app::winanim_overlay`.
#[derive(Clone, Debug)]
pub struct AnimEvent {
    pub kind: AnimKind,
    pub monitor_handle: isize,
    pub monitor_rect: TileRect,
    pub window_rect: TileRect,
    pub dock_target: (i32, i32),
    pub scale: f32,
    pub duration_ms: u32,
    pub minimize_style: MinimizeStyle,
    pub open_close_style: OpenCloseStyle,
    pub workspace_style: WorkspaceStyle,
    pub snapshot: Option<AnimSnapshot>,
}

#[derive(Clone)]
struct CachedWindow {
    rect: TileRect,
    monitor_handle: isize,
    snapshot: Option<AnimSnapshot>,
    captured_at: Instant,
}

struct State {
    cfg: AnimConfig,
    cache: HashMap<isize, CachedWindow>,
    cache_order: VecDeque<isize>,
    recent_emit: HashMap<(isize, u8), Instant>,
    pending: VecDeque<AnimEvent>,
    listener: Option<Arc<dyn Fn() + Send + Sync>>,
    thread: Option<JoinHandle<()>>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            cfg: AnimConfig::default(),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            recent_emit: HashMap::new(),
            pending: VecDeque::new(),
            listener: None,
            thread: None,
        })
    })
}

/// Registers the UI wake callback called whenever a new `AnimEvent` is queued.
pub fn set_listener(cb: Arc<dyn Fn() + Send + Sync>) {
    state().lock().listener = Some(cb);
}

/// Drains all queued animation events for `rf-app::winanim_overlay`.
pub fn take_pending() -> Vec<AnimEvent> {
    let mut s = state().lock();
    s.pending.drain(..).collect()
}

/// Computes effective duration in milliseconds for `kind`, style, and user `speed_pct`. Pure.
pub fn duration_ms_for(kind: AnimKind, open_close: OpenCloseStyle, speed_pct: u8) -> u32 {
    let base: f32 = match kind {
        AnimKind::Minimize | AnimKind::Restore => 260.0,
        AnimKind::Open => match open_close {
            OpenCloseStyle::ScaleFade | OpenCloseStyle::Slide => 200.0,
            _ => 240.0,
        },
        AnimKind::Close => match open_close {
            OpenCloseStyle::ScaleFade | OpenCloseStyle::Slide => 200.0,
            OpenCloseStyle::RetroTvOff | OpenCloseStyle::CyberGlitch => 280.0,
            OpenCloseStyle::SquareShatter | OpenCloseStyle::ThanosDissolve | OpenCloseStyle::PixelMelt => 380.0,
            OpenCloseStyle::Off => 0.0,
        },
        AnimKind::WorkspaceLeft | AnimKind::WorkspaceRight => 220.0,
    };
    let speed = (speed_pct.clamp(50, 200) as f32) / 100.0;
    (base / speed).round().clamp(90.0, 900.0) as u32
}

/// Pure eligibility rule for window animation hooks.
pub fn is_animatable_style(style: u32, ex_style: u32, is_shell: bool, rect: TileRect) -> bool {
    if is_shell {
        return false;
    }
    if style & WS_CHILD.0 != 0 || ex_style & WS_EX_TOOLWINDOW.0 != 0 {
        return false;
    }
    if style & (WS_CAPTION.0 | WS_THICKFRAME.0) == 0 {
        return false;
    }
    rect.width() >= MIN_ANIM_WIN_W && rect.height() >= MIN_ANIM_WIN_H
}

fn hwnd_of(h: isize) -> HWND {
    HWND(h as *mut _)
}

fn visual_rect(h: HWND) -> Option<TileRect> {
    let mut r = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
    };
    if !ok && unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return None;
    }
    Some(TileRect::new(r.left, r.top, r.right, r.bottom))
}

fn screen_of_rect(r: TileRect) -> Option<Screen> {
    let (cx, cy) = r.center();
    let screens = winmove::screens();
    screens
        .iter()
        .copied()
        .find(|s| cx >= s.rect.left && cx < s.rect.right && cy >= s.rect.top && cy < s.rect.bottom)
        .or_else(|| screens.into_iter().find(|s| s.primary))
}

fn scale_of_monitor(mon: isize) -> f32 {
    crate::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == mon)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0))
}

/// Captures a fast, downscaled straight-RGBA snapshot of `raw` via `PrintWindow(PW_RENDERFULLCONTENT)`.
/// Safe to call off the UI thread; returns `None` cleanly if capture is unavailable.
pub fn capture_window_snapshot(raw: isize) -> Option<AnimSnapshot> {
    if raw == 0 {
        return None;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindow(Some(h)) }.as_bool() || !unsafe { IsWindowVisible(h) }.as_bool() || unsafe { IsIconic(h) }.as_bool() {
        return None;
    }
    let mut wr = RECT::default();
    if unsafe { GetWindowRect(h, &mut wr) }.is_err() {
        return None;
    }
    let src_w = (wr.right - wr.left).max(0);
    let src_h = (wr.bottom - wr.top).max(0);
    if src_w < MIN_ANIM_WIN_W || src_h < MIN_ANIM_WIN_H || src_w > 8192 || src_h > 8192 {
        return None;
    }
    let dst_w = src_w.min(MAX_SNAP_WIDTH);
    let dst_h = ((src_h as i64 * dst_w as i64) / src_w as i64).clamp(48, MAX_SNAP_WIDTH as i64) as i32;

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let src_dc = CreateCompatibleDC(Some(screen_dc));
        let dst_dc = CreateCompatibleDC(Some(screen_dc));
        if src_dc.is_invalid() || dst_dc.is_invalid() {
            if !src_dc.is_invalid() {
                let _ = DeleteDC(src_dc);
            }
            if !dst_dc.is_invalid() {
                let _ = DeleteDC(dst_dc);
            }
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }

        let make_dib = |dc, w: i32, h_px: i32| {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h_px, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            Some((bmp, bits as *const u8))
        };

        let Some((src_bmp, _)) = make_dib(src_dc, src_w, src_h) else {
            let _ = DeleteDC(src_dc);
            let _ = DeleteDC(dst_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        };
        let Some((dst_bmp, dst_bits)) = make_dib(dst_dc, dst_w, dst_h) else {
            let _ = DeleteObject(HGDIOBJ(src_bmp.0));
            let _ = DeleteDC(src_dc);
            let _ = DeleteDC(dst_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        };

        let old_src = SelectObject(src_dc, HGDIOBJ(src_bmp.0));
        let old_dst = SelectObject(dst_dc, HGDIOBJ(dst_bmp.0));

        // PW_RENDERFULLCONTENT = 2 captures DirectComposition / hardware-accelerated windows (Electron, GPUI, browsers).
        let ok = PrintWindow(h, src_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
        let mut out = None;
        if ok && !dst_bits.is_null() {
            let _ = SetStretchBltMode(dst_dc, HALFTONE);
            if StretchBlt(dst_dc, 0, 0, dst_w, dst_h, Some(src_dc), 0, 0, src_w, src_h, SRCCOPY).as_bool() {
                let len = (dst_w as usize) * (dst_h as usize) * 4;
                let bgra = std::slice::from_raw_parts(dst_bits, len);
                // Check if the snapshot is non-blank (some protected DRM/UWP windows return all zeros).
                let non_zero = bgra.iter().step_by(64).any(|&b| b != 0);
                if non_zero {
                    let mut rgba = Vec::with_capacity(len);
                    for px in bgra.chunks_exact(4) {
                        rgba.push(px[2]); // R
                        rgba.push(px[1]); // G
                        rgba.push(px[0]); // B
                        rgba.push(255);   // opaque window surface
                    }
                    out = Some(AnimSnapshot { width: dst_w as u32, height: dst_h as u32, rgba });
                }
            }
        }

        SelectObject(src_dc, old_src);
        SelectObject(dst_dc, old_dst);
        let _ = DeleteObject(HGDIOBJ(src_bmp.0));
        let _ = DeleteObject(HGDIOBJ(dst_bmp.0));
        let _ = DeleteDC(src_dc);
        let _ = DeleteDC(dst_dc);
        let _ = ReleaseDC(None, screen_dc);
        out
    }
}

fn cache_window(raw: isize) {
    let h = hwnd_of(raw);
    let Some(rect) = visual_rect(h) else { return };
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    if !is_animatable_style(style, ex_style, is_shell_window(raw), rect) {
        return;
    }
    let Some(screen) = screen_of_rect(rect) else { return };
    let cfg = state().lock().cfg.clone();
    if !cfg.enabled || (cfg.pause_fullscreen && crate::dock::fullscreen::on_monitor(screen.rect)) {
        return;
    }
    // Skip re-capturing the same HWND if captured within the last 1.2s and rect hasn't moved.
    {
        let s = state().lock();
        if let Some(c) = s.cache.get(&raw) {
            if c.rect == rect && c.captured_at.elapsed() < Duration::from_millis(1200) {
                return;
            }
        }
    }
    let snap = capture_window_snapshot(raw);
    let mut s = state().lock();
    if !s.cfg.enabled {
        return;
    }
    s.cache.insert(
        raw,
        CachedWindow { rect, monitor_handle: screen.handle, snapshot: snap, captured_at: Instant::now() },
    );
    s.cache_order.retain(|&id| id != raw);
    s.cache_order.push_back(raw);
    while s.cache_order.len() > MAX_CACHED_WINDOWS {
        if let Some(old) = s.cache_order.pop_front() {
            s.cache.remove(&old);
        }
    }
}

fn kind_tag(kind: AnimKind) -> u8 {
    match kind {
        AnimKind::Minimize => 1,
        AnimKind::Restore => 2,
        AnimKind::Open => 3,
        AnimKind::Close => 4,
        AnimKind::WorkspaceLeft => 5,
        AnimKind::WorkspaceRight => 6,
    }
}

fn push_event(raw: isize, kind: AnimKind, screen: Screen, win_rect: TileRect, snapshot: Option<AnimSnapshot>) {
    let listener = {
        let mut s = state().lock();
        if !s.cfg.enabled {
            return;
        }
        if s.cfg.pause_fullscreen && crate::dock::fullscreen::on_monitor(screen.rect) {
            return;
        }
        let style_on = match kind {
            AnimKind::Minimize | AnimKind::Restore => s.cfg.minimize != MinimizeStyle::Off,
            AnimKind::Open | AnimKind::Close => s.cfg.open_close != OpenCloseStyle::Off,
            AnimKind::WorkspaceLeft | AnimKind::WorkspaceRight => s.cfg.workspace != WorkspaceStyle::Off,
        };
        if !style_on {
            return;
        }
        let now = Instant::now();
        let dedup_key = (raw, kind_tag(kind));
        if raw != 0 && s.recent_emit.get(&dedup_key).is_some_and(|t| now.duration_since(*t) < Duration::from_millis(COOLDOWN_MS)) {
            return;
        }
        if raw != 0 {
            s.recent_emit.insert(dedup_key, now);
            if s.recent_emit.len() > 64 {
                s.recent_emit.retain(|_, t| now.duration_since(*t) < Duration::from_secs(2));
            }
        }
        let dur = duration_ms_for(kind, s.cfg.open_close, s.cfg.speed_pct);
        let mon_rect = TileRect::new(screen.rect.left, screen.rect.top, screen.rect.right, screen.rect.bottom);
        let dock_target = ((screen.work.left + screen.work.right) / 2, screen.rect.bottom - 12);
        let ev = AnimEvent {
            kind,
            monitor_handle: screen.handle,
            monitor_rect: mon_rect,
            window_rect: win_rect,
            dock_target,
            scale: scale_of_monitor(screen.handle),
            duration_ms: dur,
            minimize_style: s.cfg.minimize,
            open_close_style: s.cfg.open_close,
            workspace_style: s.cfg.workspace,
            snapshot,
        };
        if s.pending.len() >= 4 {
            s.pending.pop_front();
        }
        s.pending.push_back(ev);
        s.listener.clone()
    };
    if let Some(cb) = listener {
        cb();
    }
}

/// Emits a workspace-switch animation (called by `vdesktop::switch_to` when switching desktops).
pub fn emit_workspace_switch(going_right: bool) {
    let cfg = state().lock().cfg.clone();
    if !cfg.enabled || cfg.workspace == WorkspaceStyle::Off {
        return;
    }
    let Some(screen) = winmove::screens().into_iter().find(|s| s.primary) else { return };
    let mon_rect = TileRect::new(screen.rect.left, screen.rect.top, screen.rect.right, screen.rect.bottom);
    let kind = if going_right { AnimKind::WorkspaceRight } else { AnimKind::WorkspaceLeft };
    push_event(0, kind, screen, mon_rect, None);
}

/// Emits a live preview animation on the primary monitor so the user can test any effect from Settings.
pub fn emit_preview(kind: AnimKind) {
    let Some(screen) = winmove::screens().into_iter().find(|s| s.primary) else { return };
    let w = (screen.work.width() / 3).clamp(380, 680);
    let h = (screen.work.height() / 3).clamp(260, 440);
    let l = screen.work.left + (screen.work.width() - w) / 2;
    let t = screen.work.top + (screen.work.height() - h) / 2;
    let win_rect = TileRect::from_xywh(l, t, w, h);
    push_event(0, kind, screen, win_rect, None);
}

fn handle_event_async(event: u32, raw: isize) {
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            cache_window(raw);
        }
        EVENT_SYSTEM_MINIMIZESTART => {
            let cached = state().lock().cache.get(&raw).cloned();
            let h = hwnd_of(raw);
            let rect = cached.as_ref().map(|c| c.rect).or_else(|| visual_rect(h));
            let Some(rect) = rect else { return };
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
            let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
            if !is_animatable_style(style, ex_style, is_shell_window(raw), rect) {
                return;
            }
            let Some(screen) = screen_of_rect(rect) else { return };
            let snap = cached.and_then(|c| c.snapshot).or_else(|| capture_window_snapshot(raw));
            push_event(raw, AnimKind::Minimize, screen, rect, snap);
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            std::thread::sleep(Duration::from_millis(16));
            let h = hwnd_of(raw);
            let Some(rect) = visual_rect(h) else { return };
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
            let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
            if !is_animatable_style(style, ex_style, is_shell_window(raw), rect) {
                return;
            }
            let Some(screen) = screen_of_rect(rect) else { return };
            let snap = capture_window_snapshot(raw).or_else(|| state().lock().cache.get(&raw).and_then(|c| c.snapshot.clone()));
            push_event(raw, AnimKind::Restore, screen, rect, snap);
        }
        EVENT_OBJECT_SHOW => {
            let h = hwnd_of(raw);
            let Some(rect) = visual_rect(h) else { return };
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
            let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
            if !is_animatable_style(style, ex_style, is_shell_window(raw), rect) {
                return;
            }
            // Only animate freshly shown windows not already cached.
            if state().lock().cache.contains_key(&raw) {
                return;
            }
            let Some(screen) = screen_of_rect(rect) else { return };
            let snap = capture_window_snapshot(raw);
            push_event(raw, AnimKind::Open, screen, rect, snap);
            cache_window(raw);
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE => {
            let hide_to_tray = state().lock().cfg.hide_to_tray;
            if event == EVENT_OBJECT_HIDE && !hide_to_tray {
                return;
            }
            // Ignore hides triggered by our own virtual desktop switches.
            if event == EVENT_OBJECT_HIDE && crate::vdesktop::is_switching() {
                return;
            }
            let cached = {
                let mut s = state().lock();
                let c = s.cache.remove(&raw);
                s.cache_order.retain(|&id| id != raw);
                c
            };
            let Some(c) = cached else { return };
            let Some(screen) = winmove::screens().into_iter().find(|s| s.handle == c.monitor_handle).or_else(|| screen_of_rect(c.rect)) else {
                return;
            };
            push_event(raw, AnimKind::Close, screen, c.rect, c.snapshot);
        }
        _ => {}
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
    if is_shell_window(raw) {
        return;
    }
    // Offload capture/style work to a short-lived worker so the WinEvent hook never delays DWM.
    std::thread::spawn(move || handle_event_async(event, raw));
}

fn start_hook_thread() {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let handle = std::thread::Builder::new().name("rf-winanim".into()).spawn(|| {
        let tid = unsafe { GetCurrentThreadId() };
        THREAD_ID.store(tid, Ordering::SeqCst);

        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = [
            unsafe { SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY, None, Some(winevent_proc), 0, 0, flags) },
            unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(winevent_proc), 0, 0, flags) },
        ];

        // Seed cache with current foreground window so an immediate close animates cleanly.
        let fg = crate::dock::foreground_root();
        if fg != 0 && !is_shell_window(fg) {
            std::thread::spawn(move || cache_window(fg));
        }

        let mut msg = MSG::default();
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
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
        state().lock().thread = Some(h);
    } else {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

fn stop_hook_thread() {
    let tid = THREAD_ID.load(Ordering::SeqCst);
    let join = state().lock().thread.take();
    if tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(j) = join {
        let _ = j.join();
    }
}

/// Synchronizes the Window Animations engine with Settings. Non-blocking.
pub fn sync(cfg: AnimConfig) {
    let want_run = cfg.enabled
        && (cfg.minimize != MinimizeStyle::Off
            || cfg.open_close != OpenCloseStyle::Off
            || cfg.workspace != WorkspaceStyle::Off);
    {
        let mut s = state().lock();
        s.cfg = cfg;
        if !want_run {
            s.cache.clear();
            s.cache_order.clear();
            s.pending.clear();
        }
    }
    if !want_run {
        stop_hook_thread();
    } else if !RUNNING.load(Ordering::Relaxed) {
        start_hook_thread();
    }
}

/// Clean shutdown called on shell exit/panic.
pub fn shutdown() {
    {
        let mut s = state().lock();
        s.cfg.enabled = false;
        s.cache.clear();
        s.cache_order.clear();
        s.pending.clear();
    }
    stop_hook_thread();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_scales_animation_duration_cleanly() {
        let normal = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 100);
        let fast = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 200);
        let slow = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 50);
        assert_eq!(normal, 380);
        assert_eq!(fast, 190);
        assert_eq!(slow, 760);
    }

    #[test]
    fn tiny_or_tool_windows_are_not_animated() {
        let big = TileRect::from_xywh(100, 100, 800, 600);
        let tiny = TileRect::from_xywh(100, 100, 60, 40);
        assert!(is_animatable_style(WS_CAPTION.0 | WS_THICKFRAME.0, 0, false, big));
        assert!(!is_animatable_style(WS_CAPTION.0 | WS_THICKFRAME.0, 0, true, big));
        assert!(!is_animatable_style(WS_CAPTION.0 | WS_THICKFRAME.0, WS_EX_TOOLWINDOW.0, false, big));
        assert!(!is_animatable_style(WS_CAPTION.0 | WS_THICKFRAME.0, 0, false, tiny));
    }
}
