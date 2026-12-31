//! Pure-Rust GPU Window Animations coordinator (`rf-win`, `windows-animations` parity).
//!
//! Zero DLL injection, 0% idle CPU/GPU:
//! - Uses cross-process `DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, 1)` (verified
//!   `S_OK` on Windows 11 26H2) on managed top-level windows so Windows' native DWM transition never
//!   fights or double-ghosts with our D3D11 HLSL shaders, and cleanly restores `0` on disable/exit.
//! - Driven purely by `SetWinEventHook` (`EVENT_SYSTEM_MINIMIZESTART`, `EVENT_OBJECT_HIDE`,
//!   `EVENT_OBJECT_DESTROY`, `EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_MOVESIZEEND`) plus direct
//!   workspace-switch calls from `crate::vdesktop`.
//! - Keeps a tiny bounded cache (max 4 recent top-level windows at crisp monitor resolution, freed
//!   immediately on disable/exit) so Minimize, Close, and Hide-to-Tray transitions have the real
//!   window pixels ready immediately for `crate::winanim_gpu`'s D3D11 DirectComposition HLSL shaders.
//! - Auto-pauses cleanly whenever a fullscreen game or app is running on the target monitor.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rf_core::tiling::TileRect;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_TRANSITIONS_FORCEDISABLED, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HALFTONE, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject, SetStretchBltMode, StretchBlt,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART,
    EVENT_SYSTEM_MOVESIZEEND, EnumWindows, GWL_EXSTYLE, GWL_STYLE, GetMessageW, GetWindowLongPtrW,
    GetWindowRect, IsIconic, IsWindow, IsWindowVisible, MSG, OBJID_WINDOW, PostThreadMessageW,
    TranslateMessage, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS, WM_QUIT, WS_CAPTION,
    WS_CHILD, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};
use windows::core::BOOL;

use crate::dock::winmove::{self, Screen};
use crate::switcher::is_shell_window;
use crate::winanim_gpu::{self, AnimJob, BgraSurface};

const MAX_CACHED_WINDOWS: usize = 6;
const MAX_MINIMIZED_WINDOWS: usize = 16;
const MAX_CAPTURE_DIM: i32 = 1280;
const MIN_ANIM_WIN_W: i32 = 160;
const MIN_ANIM_WIN_H: i32 = 110;
const COOLDOWN_MS: u64 = 250;
const STALE_FALLBACK_CACHE_MS: u64 = 1500;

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
    PerlinDissolve,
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
    /// Playback speed percentage (`50` = slower, `100` = normal, `200` = faster).
    pub speed_pct: u8,
    pub hide_to_tray: bool,
    pub pause_fullscreen: bool,
    /// Dock edge: 0 = bottom, 1 = top, 2 = left, 3 = right.
    pub dock_edge: u32,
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
            dock_edge: 0,
        }
    }
}

#[derive(Clone)]
struct CachedWindow {
    rect: TileRect,
    monitor_handle: isize,
    surface: BgraSurface,
    captured_at: Instant,
}

struct State {
    cfg: AnimConfig,
    cache: HashMap<isize, CachedWindow>,
    cache_order: VecDeque<isize>,
    /// Dedicated snapshot store for currently minimized windows so Genie Restore ALWAYS has the
    /// exact pre-minimize pixels and rect without being evicted by the active-window LRU cache.
    minimized: HashMap<isize, CachedWindow>,
    minimized_order: VecDeque<isize>,
    suppressed: HashSet<isize>,
    recent_emit: HashMap<(isize, u8), Instant>,
    thread: Option<JoinHandle<()>>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static RUNNING: AtomicBool = AtomicBool::new(false);
static OPEN_CLOSE_ON: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static EVENT_TX: OnceLock<crossbeam_channel::Sender<(u32, isize)>> = OnceLock::new();

fn event_worker_tx() -> &'static crossbeam_channel::Sender<(u32, isize)> {
    EVENT_TX.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::bounded::<(u32, isize)>(64);
        let _ = std::thread::Builder::new().name("rf-winanim-ev".into()).spawn(move || {
            while let Ok((event, raw)) = rx.recv() {
                handle_event_async(event, raw);
            }
        });
        tx
    })
}

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            cfg: AnimConfig::default(),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            minimized: HashMap::new(),
            minimized_order: VecDeque::new(),
            suppressed: HashSet::new(),
            recent_emit: HashMap::new(),
            thread: None,
        })
    })
}

/// True while RustyFiles' GPU Window Animations engine owns DWM close/open transitions globally
/// (so `dock::launch` keeps `DWMWA_TRANSITIONS_FORCEDISABLED` on after a restore). When
/// `open_close == Off`, DWM transitions are only suppressed around Minimize/Restore so Windows'
/// normal open/close animations remain completely untouched.
pub fn is_managing_transitions() -> bool {
    let s = state().lock();
    s.cfg.enabled && s.cfg.open_close != OpenCloseStyle::Off
}

/// True while RustyFiles' GPU Window Animations engine handles Minimize/Restore animations.
pub fn is_handling_minimize() -> bool {
    let s = state().lock();
    s.cfg.enabled && s.cfg.minimize != MinimizeStyle::Off
}

/// Computes effective duration in milliseconds for `kind`, style, and user `speed_pct`. Pure.
pub fn duration_ms_for(kind: AnimKind, open_close: OpenCloseStyle, speed_pct: u8) -> u32 {
    let base: f32 = match kind {
        AnimKind::Minimize | AnimKind::Restore => 280.0,
        AnimKind::Open => 190.0,
        AnimKind::Close => match open_close {
            OpenCloseStyle::ScaleFade | OpenCloseStyle::Slide => 200.0,
            OpenCloseStyle::RetroTvOff | OpenCloseStyle::CyberGlitch => 300.0,
            OpenCloseStyle::PerlinDissolve => 380.0,
            OpenCloseStyle::SquareShatter | OpenCloseStyle::ThanosDissolve | OpenCloseStyle::PixelMelt => 440.0,
            OpenCloseStyle::Off => 0.0,
        },
        AnimKind::WorkspaceLeft | AnimKind::WorkspaceRight => 240.0,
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

fn set_dwm_transition_disabled(raw: isize, disabled: bool) -> bool {
    if raw == 0 {
        return false;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindow(Some(h)) }.as_bool() {
        return false;
    }
    let val: i32 = i32::from(disabled);
    unsafe {
        DwmSetWindowAttribute(
            h,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok()
    }
}

fn suppress_if_eligible(raw: isize) {
    if raw == 0 || is_shell_window(raw) {
        return;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindow(Some(h)) }.as_bool() || !unsafe { IsWindowVisible(h) }.as_bool() {
        return;
    }
    let Some(rect) = visual_rect(h) else { return };
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    if !is_animatable_style(style, ex_style, false, rect) {
        return;
    }
    let want = {
        let s = state().lock();
        // Only suppress DWM transitions globally when Open/Close effects are active.
        // When open_close == Off, Minimize/Restore suppresses DWM strictly per-window during Genie.
        s.cfg.enabled && s.cfg.open_close != OpenCloseStyle::Off
    };
    if want && set_dwm_transition_disabled(raw, true) {
        state().lock().suppressed.insert(raw);
    }
}

fn sweep_suppress_all() {
    unsafe extern "system" fn cb(hwnd: HWND, _: LPARAM) -> BOOL {
        suppress_if_eligible(hwnd.0 as isize);
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(0));
    }
}

fn restore_all_transitions() {
    let list: Vec<isize> = state().lock().suppressed.drain().collect();
    for h in list {
        set_dwm_transition_disabled(h, false);
    }
}

/// Captures a crisp BGRA8888 snapshot of `raw` via `PrintWindow(PW_RENDERFULLCONTENT)`, cropping
/// cleanly to its visible `DWMWA_EXTENDED_FRAME_BOUNDS` so invisible shadow margins are excluded.
pub fn capture_window_bgra(raw: isize) -> Option<BgraSurface> {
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
    let ext = visual_rect(h).unwrap_or(TileRect::new(wr.left, wr.top, wr.right, wr.bottom));
    let full_w = (wr.right - wr.left).max(0);
    let full_h = (wr.bottom - wr.top).max(0);
    let crop_x = (ext.left - wr.left).clamp(0, full_w);
    let crop_y = (ext.top - wr.top).clamp(0, full_h);
    let crop_w = ext.width().clamp(0, full_w - crop_x);
    let crop_h = ext.height().clamp(0, full_h - crop_y);
    if crop_w < MIN_ANIM_WIN_W || crop_h < MIN_ANIM_WIN_H || full_w > 8192 || full_h > 8192 {
        return None;
    }

    let scale = (MAX_CAPTURE_DIM as f32 / crop_w.max(crop_h) as f32).min(1.0);
    let dst_w = ((crop_w as f32 * scale).round() as i32).max(64);
    let dst_h = ((crop_h as f32 * scale).round() as i32).max(48);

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
                    biHeight: -h_px,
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

        let Some((src_bmp, _)) = make_dib(src_dc, full_w, full_h) else {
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

        let ok = PrintWindow(h, src_dc, PRINT_WINDOW_FLAGS(2)).as_bool();
        let mut out = None;
        if ok && !dst_bits.is_null() {
            let _ = SetStretchBltMode(dst_dc, HALFTONE);
            let copied = if dst_w == crop_w && dst_h == crop_h {
                BitBlt(dst_dc, 0, 0, dst_w, dst_h, Some(src_dc), crop_x, crop_y, SRCCOPY).is_ok()
            } else {
                StretchBlt(dst_dc, 0, 0, dst_w, dst_h, Some(src_dc), crop_x, crop_y, crop_w, crop_h, SRCCOPY).as_bool()
            };
            if copied {
                let len = (dst_w as usize) * (dst_h as usize) * 4;
                let slice = std::slice::from_raw_parts(dst_bits, len);
                let non_zero = slice.iter().step_by(96).any(|&b| b != 0);
                if non_zero {
                    let mut bgra = slice.to_vec();
                    // Force opaque alpha = 255 on captured top-level window surfaces.
                    for px in bgra.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                    out = Some(BgraSurface { width: dst_w as u32, height: dst_h as u32, bgra });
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
        out.or_else(|| {
            let fg = crate::dock::foreground_root();
            (fg == raw).then(|| capture_screen_rect_bgra(ext)).flatten()
        })
    }
}

/// Captures a screen rectangle directly via fast desktop `BitBlt` (used for real-pixel Workspace Slide).
fn capture_screen_rect_bgra(r: TileRect) -> Option<BgraSurface> {
    let w = r.width();
    let h = r.height();
    if w < 64 || h < 64 || w > 8192 || h > 8192 {
        return None;
    }
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
            return None;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(None, screen_dc);
            return None;
        };
        let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
        let mut out = None;
        if !bits.is_null() && BitBlt(mem_dc, 0, 0, w, h, Some(screen_dc), r.left, r.top, SRCCOPY).is_ok() {
            let len = (w as usize) * (h as usize) * 4;
            let mut bgra = std::slice::from_raw_parts(bits as *const u8, len).to_vec();
            for px in bgra.chunks_exact_mut(4) {
                px[3] = 255;
            }
            out = Some(BgraSurface { width: w as u32, height: h as u32, bgra });
        }
        SelectObject(mem_dc, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        out
    }
}

fn cache_window(raw: isize) {
    let cfg = state().lock().cfg.clone();
    // When Open/Close effects are Off, skip background snapshot caching & global DWM suppression:
    // `on_before_minimize` already captures live pixels right before Genie minimizes a window.
    if !cfg.enabled || cfg.open_close == OpenCloseStyle::Off {
        return;
    }
    let h = hwnd_of(raw);
    let Some(rect) = visual_rect(h) else { return };
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    if !is_animatable_style(style, ex_style, is_shell_window(raw), rect) {
        return;
    }
    let Some(screen) = screen_of_rect(rect) else { return };
    if cfg.pause_fullscreen && crate::dock::fullscreen::on_monitor(screen.rect) {
        return;
    }
    suppress_if_eligible(raw);
    {
        let s = state().lock();
        if let Some(c) = s.cache.get(&raw) {
            if c.rect == rect && c.captured_at.elapsed() < Duration::from_millis(900) {
                return;
            }
        }
    }
    let Some(surface) = capture_window_bgra(raw) else { return };
    let mut s = state().lock();
    if !s.cfg.enabled {
        return;
    }
    s.cache.insert(
        raw,
        CachedWindow { rect, monitor_handle: screen.handle, surface, captured_at: Instant::now() },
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

fn dock_anchor_for(screen: Screen, edge: u32) -> (i32, i32) {
    match edge {
        1 => ((screen.work.left + screen.work.right) / 2, screen.rect.top + 12),    // Top
        2 => (screen.rect.left + 12, (screen.work.top + screen.work.bottom) / 2),    // Left
        3 => (screen.rect.right - 12, (screen.work.top + screen.work.bottom) / 2),   // Right
        _ => ((screen.work.left + screen.work.right) / 2, screen.rect.bottom - 12),  // Bottom
    }
}

fn dock_target_and_neck(raw: isize, screen: Screen, edge: u32) -> ((i32, i32), f32) {
    // Prefer the window's actual live icon rectangle on the Dock (reported by `dock/middle.rs`
    // into `shellhook::MIN_TARGETS`) so Genie minimizes directly into and restores directly out
    // of THAT specific app's icon!
    if raw != 0 {
        if let Some([l, t, r, b]) = crate::shellhost::shellhook::icon_rect_for(raw, Some(screen.handle)) {
            let cx = (l + r) / 2;
            let cy = (t + b) / 2;
            let icon_span = if edge >= 2 { (b - t) as f32 } else { (r - l) as f32 };
            let neck = (icon_span * 0.72).clamp(24.0, 56.0);
            return ((cx, cy), neck);
        }
    }
    (dock_anchor_for(screen, edge), 36.0)
}

fn dispatch_job(
    raw: isize,
    kind: AnimKind,
    screen: Screen,
    win_rect: TileRect,
    surface: BgraSurface,
    on_almost_done: Option<Box<dyn FnOnce() + Send>>,
) -> bool {
    let job = {
        let mut s = state().lock();
        if !s.cfg.enabled {
            if let Some(cb) = on_almost_done {
                cb();
            }
            return false;
        }
        if s.cfg.pause_fullscreen && crate::dock::fullscreen::on_monitor(screen.rect) {
            if let Some(cb) = on_almost_done {
                cb();
            }
            return false;
        }
        let style_on = match kind {
            AnimKind::Minimize | AnimKind::Restore => s.cfg.minimize != MinimizeStyle::Off,
            AnimKind::Open | AnimKind::Close => s.cfg.open_close != OpenCloseStyle::Off,
            AnimKind::WorkspaceLeft | AnimKind::WorkspaceRight => s.cfg.workspace != WorkspaceStyle::Off,
        };
        if !style_on {
            if let Some(cb) = on_almost_done {
                cb();
            }
            return false;
        }
        let now = Instant::now();
        let dedup_key = (raw, kind_tag(kind));
        if raw != 0 && s.recent_emit.get(&dedup_key).is_some_and(|t| now.duration_since(*t) < Duration::from_millis(COOLDOWN_MS)) {
            if let Some(cb) = on_almost_done {
                cb();
            }
            return false;
        }
        if raw != 0 {
            s.recent_emit.insert(dedup_key, now);
            if s.recent_emit.len() > 64 {
                s.recent_emit.retain(|_, t| now.duration_since(*t) < Duration::from_secs(2));
            }
        }
        let dur = duration_ms_for(kind, s.cfg.open_close, s.cfg.speed_pct);
        let mon_rect = TileRect::new(screen.rect.left, screen.rect.top, screen.rect.right, screen.rect.bottom);
        let (dock_target, neck_width) = dock_target_and_neck(raw, screen, s.cfg.dock_edge);
        AnimJob {
            kind,
            restore_hwnd: if kind == AnimKind::Restore { raw } else { 0 },
            monitor_rect: mon_rect,
            window_rect: win_rect,
            dock_target,
            neck_width,
            dock_edge: s.cfg.dock_edge,
            duration_ms: dur,
            minimize_style: s.cfg.minimize,
            open_close_style: s.cfg.open_close,
            workspace_style: s.cfg.workspace,
            surface,
            on_almost_done,
        }
    };
    winanim_gpu::submit(job);
    true
}

fn store_minimized_snapshot(raw: isize, entry: CachedWindow) {
    let mut s = state().lock();
    s.minimized.insert(raw, entry);
    s.minimized_order.retain(|&id| id != raw);
    s.minimized_order.push_back(raw);
    while s.minimized_order.len() > MAX_MINIMIZED_WINDOWS {
        if let Some(old) = s.minimized_order.pop_front() {
            s.minimized.remove(&old);
        }
    }
}

/// Called synchronously right BEFORE a window minimizes (from `HSHELL_GETMINRECT` and
/// `dock::launch::minimize`) while the window is still visible on screen (`!IsIconic`).
/// Captures the exact live rect & pixels for both maximized and unmaximized windows, ensures
/// Windows' own DWM transition is suppressed, saves the snapshot for Genie Restore, and starts
/// our GPU minimize shader immediately with zero flicker or overlap.
pub fn on_before_minimize(raw: isize) {
    if raw == 0 || is_shell_window(raw) || !is_handling_minimize() {
        return;
    }
    let h = hwnd_of(raw);
    if !unsafe { IsWindow(Some(h)) }.as_bool()
        || !unsafe { IsWindowVisible(h) }.as_bool()
        || unsafe { IsIconic(h) }.as_bool()
    {
        return;
    }
    let Some(rect) = visual_rect(h) else { return };
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
    if !is_animatable_style(style, ex_style, false, rect) {
        return;
    }
    let Some(screen) = screen_of_rect(rect) else { return };

    // Ensure Windows' built-in DWM minimize animation stays disabled right before minimize runs.
    if set_dwm_transition_disabled(raw, true) {
        state().lock().suppressed.insert(raw);
    }

    let surface = capture_window_bgra(raw).or_else(|| {
        let s = state().lock();
        s.cache
            .get(&raw)
            .filter(|c| c.rect == rect && c.captured_at.elapsed() < Duration::from_millis(STALE_FALLBACK_CACHE_MS))
            .map(|c| c.surface.clone())
    });
    let Some(surface) = surface else { return };

    let snap = CachedWindow {
        rect,
        monitor_handle: screen.handle,
        surface: surface.clone(),
        captured_at: Instant::now(),
    };
    store_minimized_snapshot(raw, snap.clone());
    {
        let mut s = state().lock();
        s.cache.insert(raw, snap);
        s.cache_order.retain(|&id| id != raw);
        s.cache_order.push_back(raw);
    }
    dispatch_job(raw, AnimKind::Minimize, screen, rect, surface, None);
}

/// Plays a smooth Reverse Genie (or configured restore effect) rising out of `raw`'s exact Dock
/// icon up to its pre-minimize rect, invoking `on_reveal` once the shader reaches ~88% so the
/// real window appears seamlessly underneath our final frame with zero overlap or blank flash.
/// Must be called from a background thread (never the UI thread).
pub fn animate_restore_blocking(raw: isize, on_reveal: impl FnOnce() + Send + 'static) {
    if raw == 0 || is_shell_window(raw) || !is_handling_minimize() {
        on_reveal();
        return;
    }
    // Keep DWM transition suppressed so Windows never plays a competing fade/zoom on reveal.
    if set_dwm_transition_disabled(raw, true) {
        state().lock().suppressed.insert(raw);
    }
    let snap = {
        let mut s = state().lock();
        let entry = s.minimized.remove(&raw);
        s.minimized_order.retain(|&id| id != raw);
        entry
    };
    let Some(snap) = snap else {
        on_reveal();
        return;
    };
    let Some(screen) = winmove::screens()
        .into_iter()
        .find(|s| s.handle == snap.monitor_handle)
        .or_else(|| screen_of_rect(snap.rect))
    else {
        on_reveal();
        return;
    };

    let dur_ms = {
        let s = state().lock();
        duration_ms_for(AnimKind::Restore, s.cfg.open_close, s.cfg.speed_pct)
    };
    let (tx, rx) = crossbeam_channel::bounded::<()>(1);
    let dispatched = dispatch_job(
        raw,
        AnimKind::Restore,
        screen,
        snap.rect,
        snap.surface,
        Some(Box::new(move || {
            on_reveal();
            let _ = tx.send(());
        })),
    );
    if dispatched {
        let _ = rx.recv_timeout(Duration::from_millis((dur_ms as u64) + 350));
    }
}

/// Captures the real outgoing primary monitor screen right before a Virtual Desktop switch and
/// slides it cleanly off-screen on the GPU.
pub fn emit_workspace_switch(going_right: bool) {
    let cfg = state().lock().cfg.clone();
    if !cfg.enabled || cfg.workspace == WorkspaceStyle::Off {
        return;
    }
    let Some(screen) = winmove::screens().into_iter().find(|s| s.primary) else { return };
    if cfg.pause_fullscreen && crate::dock::fullscreen::on_monitor(screen.rect) {
        return;
    }
    let mon_rect = TileRect::new(screen.rect.left, screen.rect.top, screen.rect.right, screen.rect.bottom);
    let Some(surface) = capture_screen_rect_bgra(mon_rect) else { return };
    let kind = if going_right { AnimKind::WorkspaceRight } else { AnimKind::WorkspaceLeft };
    dispatch_job(0, kind, screen, mon_rect, surface, None);
}

/// Plays a live GPU preview of `kind` using the current foreground window (or a styled card).
pub fn emit_preview(kind: AnimKind) {
    let fg = crate::dock::foreground_root();
    if fg != 0 && !is_shell_window(fg) {
        if let (Some(rect), Some(surface)) = (visual_rect(hwnd_of(fg)), capture_window_bgra(fg)) {
            if let Some(screen) = screen_of_rect(rect) {
                dispatch_job(0, kind, screen, rect, surface, None);
                return;
            }
        }
    }
    let Some(screen) = winmove::screens().into_iter().find(|s| s.primary) else { return };
    let w = (screen.work.width() / 3).clamp(480, 760);
    let h = (screen.work.height() / 3).clamp(320, 480);
    let l = screen.work.left + (screen.work.width() - w) / 2;
    let t = screen.work.top + (screen.work.height() - h) / 2;
    let rect = TileRect::from_xywh(l, t, w, h);
    if let Some(surface) = capture_screen_rect_bgra(rect) {
        dispatch_job(0, kind, screen, rect, surface, None);
    }
}

fn handle_event_async(event: u32, raw: isize) {
    match event {
        EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_SHOW | EVENT_SYSTEM_MOVESIZEEND => {
            // Keep DWM transition disabled and snapshot cache fresh for instant Minimize/Close shaders.
            // Intentionally do NOT draw an Open overlay over an already-visible newly opened window
            // (cross-process DWMWA_CLOAK is E_ACCESSDENIED, so an Open overlay causes double-ghosting).
            cache_window(raw);
        }
        EVENT_SYSTEM_MINIMIZESTART => {
            let already_captured = {
                let s = state().lock();
                s.minimized
                    .get(&raw)
                    .is_some_and(|c| c.captured_at.elapsed() < Duration::from_millis(600))
            };
            if already_captured {
                return;
            }
            let h = hwnd_of(raw);
            let live_rect = (!unsafe { IsIconic(h) }.as_bool()).then(|| visual_rect(h)).flatten();
            let live_surface = live_rect.and_then(|_| capture_window_bgra(raw));
            let (rect, surface) = match (live_rect, live_surface) {
                (Some(r), Some(surf)) => (r, surf),
                _ => {
                    let fresh_cached = {
                        let s = state().lock();
                        s.cache
                            .get(&raw)
                            .filter(|c| c.captured_at.elapsed() < Duration::from_millis(STALE_FALLBACK_CACHE_MS))
                            .cloned()
                    };
                    let Some(c) = fresh_cached else { return };
                    (c.rect, c.surface)
                }
            };
            let Some(screen) = screen_of_rect(rect) else { return };
            store_minimized_snapshot(
                raw,
                CachedWindow { rect, monitor_handle: screen.handle, surface: surface.clone(), captured_at: Instant::now() },
            );
            dispatch_job(raw, AnimKind::Minimize, screen, rect, surface, None);
        }
        EVENT_SYSTEM_MINIMIZEEND => {
            // Clean up saved minimized entry and restore DWM transitions if open_close is Off.
            let restore_dwm = {
                let mut s = state().lock();
                s.minimized.remove(&raw);
                s.minimized_order.retain(|&id| id != raw);
                let off = s.cfg.open_close == OpenCloseStyle::Off;
                if off {
                    s.suppressed.remove(&raw);
                }
                off
            };
            if restore_dwm {
                set_dwm_transition_disabled(raw, false);
            } else {
                cache_window(raw);
            }
        }
        EVENT_OBJECT_DESTROY | EVENT_OBJECT_HIDE => {
            let (oc_off, hide_to_tray) = {
                let s = state().lock();
                (s.cfg.open_close == OpenCloseStyle::Off, s.cfg.hide_to_tray)
            };
            if event == EVENT_OBJECT_DESTROY {
                let mut s = state().lock();
                s.suppressed.remove(&raw);
                s.minimized.remove(&raw);
                s.minimized_order.retain(|&id| id != raw);
            }
            if oc_off || (event == EVENT_OBJECT_HIDE && !hide_to_tray) {
                return;
            }
            // Ignore hides triggered by our own virtual desktop switches or minimize transitions.
            if event == EVENT_OBJECT_HIDE && (crate::vdesktop::is_switching() || unsafe { IsIconic(hwnd_of(raw)) }.as_bool()) {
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
            dispatch_job(raw, AnimKind::Close, screen, c.rect, c.surface, None);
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
    // Skip foreground/show/hide/movesize events completely when Open/Close animations are Off
    // (avoiding both worker wakeups and PrintWindow work). Minimize/Restore/Destroy still run.
    if !OPEN_CLOSE_ON.load(Ordering::Relaxed)
        && matches!(
            event,
            EVENT_SYSTEM_FOREGROUND | EVENT_OBJECT_SHOW | EVENT_OBJECT_HIDE | EVENT_SYSTEM_MOVESIZEEND
        )
    {
        return;
    }
    let raw = hwnd.0 as isize;
    if is_shell_window(raw) {
        return;
    }
    let _ = event_worker_tx().try_send((event, raw));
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
            unsafe { SetWinEventHook(EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND, None, Some(winevent_proc), 0, 0, flags) },
        ];

        winanim_gpu::warm_up();
        sweep_suppress_all();
        let fg = crate::dock::foreground_root();
        if fg != 0 && OPEN_CLOSE_ON.load(Ordering::Relaxed) && !is_shell_window(fg) {
            let _ = event_worker_tx().try_send((EVENT_SYSTEM_FOREGROUND, fg));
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
    let close_off = !cfg.enabled || cfg.open_close == OpenCloseStyle::Off;
    OPEN_CLOSE_ON.store(!close_off, Ordering::Relaxed);
    {
        let mut s = state().lock();
        s.cfg = cfg;
        if close_off {
            s.cache.clear();
            s.cache_order.clear();
        }
        if !want_run {
            s.minimized.clear();
            s.minimized_order.clear();
        }
    }
    if !want_run {
        stop_hook_thread();
        restore_all_transitions();
    } else {
        if close_off {
            // Release DWM transition suppression on non-minimized windows when open/close is Off.
            let to_restore: Vec<isize> = {
                let mut s = state().lock();
                let list: Vec<isize> = s
                    .suppressed
                    .iter()
                    .copied()
                    .filter(|h| !s.minimized.contains_key(h))
                    .collect();
                for h in &list {
                    s.suppressed.remove(h);
                }
                list
            };
            for h in to_restore {
                set_dwm_transition_disabled(h, false);
            }
        }
        if !RUNNING.load(Ordering::Relaxed) {
            start_hook_thread();
        }
    }
}

/// Total BGRA pixel bytes currently retained in the animation snapshot caches.
pub fn cached_bytes() -> usize {
    let s = state().lock();
    let a: usize = s.cache.values().map(|c| c.surface.bgra.len()).sum();
    let b: usize = s.minimized.values().map(|c| c.surface.bgra.len()).sum();
    a + b
}

/// Drops dead HWNDs and stale idle close snapshots (>15s old) from the animation cache while
/// keeping live minimized window snapshots intact for Genie Restore. Returns bytes freed.
pub fn clear_idle_caches() -> usize {
    let before = cached_bytes();
    let now = Instant::now();
    let mut guard = state().lock();
    let s = &mut *guard;
    let is_alive = |h: isize| h != 0 && unsafe { IsWindow(Some(hwnd_of(h))) }.as_bool();
    s.cache.retain(|&h, c| is_alive(h) && now.duration_since(c.captured_at) < Duration::from_secs(15));
    s.cache_order.retain(|h| s.cache.contains_key(h));
    s.minimized.retain(|&h, _| is_alive(h) && unsafe { IsIconic(hwnd_of(h)) }.as_bool());
    s.minimized_order.retain(|h| s.minimized.contains_key(h));
    s.suppressed.retain(|&h| is_alive(h));
    s.recent_emit.retain(|_, t| now.duration_since(*t) < Duration::from_secs(30));
    drop(guard);
    before.saturating_sub(cached_bytes())
}

/// Clean shutdown called on shell exit/panic. Restores all DWM transitions cleanly.
pub fn shutdown() {
    OPEN_CLOSE_ON.store(false, Ordering::Relaxed);
    {
        let mut s = state().lock();
        s.cfg.enabled = false;
        s.cache.clear();
        s.cache_order.clear();
        s.minimized.clear();
        s.minimized_order.clear();
    }
    stop_hook_thread();
    restore_all_transitions();
    winanim_gpu::shutdown_worker();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_scales_animation_duration_cleanly() {
        let normal = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 100);
        let fast = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 200);
        let slow = duration_ms_for(AnimKind::Close, OpenCloseStyle::ThanosDissolve, 50);
        assert_eq!(normal, 440);
        assert_eq!(fast, 220);
        assert_eq!(slow, 880);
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
