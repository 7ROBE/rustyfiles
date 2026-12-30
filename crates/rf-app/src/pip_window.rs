//! Live Region Picture-in-Picture (`Win+Ctrl+P`) — always-on-top HyperGlass mini-window backed by
//! zero-copy hardware `DwmRegisterThumbnail`, with live visual sub-region cropping (`rcSource`),
//! live opacity stepping, click-to-focus source window, `Esc` / close button exit, and automatic
//! close whenever the source window closes, hides, or becomes invalid.

use std::time::Duration;

use gpui::*;
use rf_ui::tokens::icon;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextW, HWND_TOPMOST, IsWindow, IsWindowVisible, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SetWindowPos,
};

use crate::t;
use crate::theme::Palette;

const HEADER_H: f32 = 34.0;
const PAD_LPX: f32 = 4.0;

struct ActivePip {
    window: AnyWindowHandle,
    hwnd: isize,
    source_hwnd: isize,
}
impl Global for ActivePip {}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<ActivePip>().is_some()
}

/// Closes the active Live PiP window immediately (safe to call from inside or outside the view).
pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActivePip>().map(|a| a.window) else { return };
    cx.remove_global::<ActivePip>();
    // Defer `window.remove_window()` so calling `close(cx)` from inside a click handler on `PipView`
    // itself never fails with a re-entrant window borrow (`active.update` returns Err when already
    // inside that window's update, which previously left the window stuck open!).
    cx.defer(move |cx| {
        let _ = active.update(cx, |_, window, _| window.remove_window());
    });
}

/// Toggles Live Region PiP targeting the current foreground manageable window.
pub fn toggle_for_foreground(cx: &mut App) {
    let fg = rf_win::dock::foreground_root();
    if let Some(active) = cx.try_global::<ActivePip>() {
        if fg == 0 || active.source_hwnd == fg || active.hwnd == fg || rf_win::switcher::is_shell_window(fg) {
            close(cx);
            return;
        }
    }
    if fg == 0 || rf_win::switcher::is_shell_window(fg) {
        return;
    }
    open_for(fg, cx);
}

fn read_title(h: isize) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetWindowTextW(HWND(h as *mut _), &mut buf) };
    if n <= 0 {
        return t!("Canlı PiP").to_string();
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// Checks whether `source_hwnd` is still a live, visible window with a valid DWM thumbnail surface.
fn source_is_alive(source_hwnd: isize, thumb: isize) -> bool {
    if source_hwnd == 0 {
        return false;
    }
    let h = HWND(source_hwnd as *mut _);
    if !unsafe { IsWindow(Some(h)) }.as_bool() || !unsafe { IsWindowVisible(h) }.as_bool() {
        return false;
    }
    if thumb != 0 {
        let Ok(sz) = (unsafe { DwmQueryThumbnailSourceSize(thumb) }) else {
            return false;
        };
        if sz.cx <= 1 || sz.cy <= 1 {
            return false;
        }
    }
    true
}

pub fn open_for(source_hwnd: isize, cx: &mut App) {
    if let Some(prev) = cx.try_global::<ActivePip>().map(|a| a.window) {
        cx.remove_global::<ActivePip>();
        let _ = prev.update(cx, |_, window, _| window.remove_window());
    }
    if source_hwnd == 0 || !source_is_alive(source_hwnd, 0) {
        return;
    }
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(460.), px(300.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(260.), px(170.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    let title = read_title(source_hwnd);
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::switcher::mark_shell_window(hwnd);
            unsafe {
                let _ = SetWindowPos(
                    HWND(hwnd as *mut _),
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        cx.new(|cx| PipView::new(hwnd, source_hwnd, title, window, cx))
    }) {
        Ok((win, view)) => {
            let pip_hwnd = view.read(cx).hwnd;
            cx.set_global(ActivePip { window: win, hwnd: pip_hwnd, source_hwnd });
        }
        Err(e) => log::warn!("pip: could not open PiP window: {e:#}"),
    }
}

/// Normalized sub-region crop `[x0, y0, x1, y1]` in `0.0..=1.0`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CropNorm {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl CropNorm {
    pub const FULL: Self = Self { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };

    pub fn is_cropped(self) -> bool {
        self.x0 > 0.01 || self.y0 > 0.01 || self.x1 < 0.99 || self.y1 < 0.99
    }

    /// Composes a normalized sub-box `[nx0, ny0, nx1, ny1]` (relative to the currently shown image
    /// rectangle) onto `self`. Pure.
    pub fn compose(self, nx0: f32, ny0: f32, nx1: f32, ny1: f32) -> Self {
        let cw = (self.x1 - self.x0).max(0.01);
        let ch = (self.y1 - self.y0).max(0.01);
        Self {
            x0: (self.x0 + nx0.clamp(0.0, 1.0) * cw).clamp(0.0, 0.98),
            y0: (self.y0 + ny0.clamp(0.0, 1.0) * ch).clamp(0.0, 0.98),
            x1: (self.x0 + nx1.clamp(0.0, 1.0) * cw).clamp(0.02, 1.0),
            y1: (self.y0 + ny1.clamp(0.0, 1.0) * ch).clamp(0.02, 1.0),
        }
    }
}

/// Pure helper mapping two drag endpoints in client logical px onto normalized coordinates inside
/// the actual rendered thumbnail box `thumb_box` (`[left, top, width, height]` in client logical px).
pub(crate) fn drag_to_crop_norm(
    a: (f32, f32),
    b: (f32, f32),
    thumb_box: [f32; 4],
) -> Option<[f32; 4]> {
    let [bl, bt, bw, bh] = thumb_box;
    if bw < 8.0 || bh < 8.0 {
        return None;
    }
    let x0 = ((a.0.min(b.0) - bl) / bw).clamp(0.0, 1.0);
    let x1 = ((a.0.max(b.0) - bl) / bw).clamp(0.0, 1.0);
    let y0 = ((a.1.min(b.1) - bt) / bh).clamp(0.0, 1.0);
    let y1 = ((a.1.max(b.1) - bt) / bh).clamp(0.0, 1.0);
    if (x1 - x0) < 0.04 || (y1 - y0) < 0.04 {
        return None;
    }
    Some([x0, y0, x1, y1])
}

struct PipView {
    hwnd: isize,
    source_hwnd: isize,
    title: String,
    thumb: isize,
    opacity_pct: u8,
    crop: CropNorm,
    crop_mode: bool,
    /// Last placed thumbnail rectangle in client logical px (`[left, top, width, height]`) so crop
    /// drags map 1:1 to exact source pixels even with letterboxing.
    thumb_box_lpx: [f32; 4],
    drag_start: Option<Point<Pixels>>,
    drag_now: Option<Point<Pixels>>,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _watch: Task<()>,
}

impl Drop for PipView {
    fn drop(&mut self) {
        if self.thumb != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.thumb) };
            self.thumb = 0;
        }
        if self.hwnd != 0 {
            rf_win::switcher::unmark_shell_window(self.hwnd);
        }
    }
}

impl PipView {
    fn new(hwnd: isize, source_hwnd: isize, title: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActivePip>() {
                cx.remove_global::<ActivePip>();
            }
            true
        });
        let thumb = if hwnd != 0 && source_hwnd != 0 {
            unsafe { DwmRegisterThumbnail(HWND(hwnd as *mut _), HWND(source_hwnd as *mut _)) }.unwrap_or(0)
        } else {
            0
        };
        let watch = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(300)).await;
                let alive = source_is_alive(source_hwnd, thumb);
                if !alive {
                    let _ = this.update(cx, |this, cx| {
                        // Immediately hide/unregister thumbnail so no black ghost frame remains.
                        if this.thumb != 0 {
                            let _ = unsafe { DwmUnregisterThumbnail(this.thumb) };
                            this.thumb = 0;
                        }
                        cx.defer(|cx| close(cx));
                    });
                    break;
                }
                let next_title = read_title(source_hwnd);
                let _ = this.update(cx, |this, cx| {
                    if !next_title.is_empty() && this.title != next_title {
                        this.title = next_title;
                        cx.notify();
                    }
                });
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            hwnd,
            source_hwnd,
            title,
            thumb,
            opacity_pct: 100,
            crop: CropNorm::FULL,
            crop_mode: false,
            thumb_box_lpx: [PAD_LPX, HEADER_H + PAD_LPX, 440.0 - PAD_LPX * 2.0, 290.0 - HEADER_H - PAD_LPX * 2.0],
            drag_start: None,
            drag_now: None,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _watch: watch,
        }
    }

    fn close_self(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.thumb != 0 {
            let _ = unsafe { DwmUnregisterThumbnail(self.thumb) };
            self.thumb = 0;
        }
        if cx.has_global::<ActivePip>() {
            cx.remove_global::<ActivePip>();
        }
        window.remove_window();
    }

    /// Computes and updates the DWM thumbnail placement.
    ///
    /// IMPORTANT DWM RULE: DWM thumbnails composite ABOVE everything painted by GPUI inside the
    /// destination window, so a GPUI selection rectangle drawn "on top" of a full-frame DWM preview
    /// would be completely invisible underneath it. Therefore, while the user is actively dragging
    /// a crop rectangle (`crop_mode` + `drag_start`/`drag_now`), we dynamically update `rcSource`
    /// AND `rcDestination` live to match the exact dragged box — giving instant WYSIWYG visual
    /// feedback directly in hardware while GPUI paints crisp corner brackets & border around it!
    fn sync_thumbnail(&mut self, window: &Window) {
        if self.thumb == 0 {
            return;
        }
        let scale = window.scale_factor().max(1.0);
        let vp = window.viewport_size();
        let top_px = (HEADER_H * scale).round() as i32;
        let pad_px = (PAD_LPX * scale).round() as i32;
        let dst_w = ((f32::from(vp.width) * scale).round() as i32 - pad_px * 2).max(16);
        let dst_h = ((f32::from(vp.height) * scale).round() as i32 - top_px - pad_px * 2).max(16);

        let Ok(src_sz) = (unsafe { DwmQueryThumbnailSourceSize(self.thumb) }) else {
            return;
        };
        if src_sz.cx <= 0 || src_sz.cy <= 0 {
            return;
        }

        // Base source rect for the committed crop.
        let base_sx0 = (src_sz.cx as f32 * self.crop.x0).round() as i32;
        let base_sy0 = (src_sz.cy as f32 * self.crop.y0).round() as i32;
        let base_sx1 = (src_sz.cx as f32 * self.crop.x1).round().max((base_sx0 + 16) as f32) as i32;
        let base_sy1 = (src_sz.cy as f32 * self.crop.y1).round().max((base_sy0 + 16) as f32) as i32;
        let base_src = RECT {
            left: base_sx0.clamp(0, src_sz.cx - 1),
            top: base_sy0.clamp(0, src_sz.cy - 1),
            right: base_sx1.clamp(1, src_sz.cx),
            bottom: base_sy1.clamp(1, src_sz.cy),
        };
        let src_w = (base_src.right - base_src.left).max(1) as f32;
        let src_h = (base_src.bottom - base_src.top).max(1) as f32;

        // Aspect-fit base thumbnail inside client canvas.
        let fit = (dst_w as f32 / src_w).min(dst_h as f32 / src_h);
        let fw = (src_w * fit).round() as i32;
        let fh = (src_h * fit).round() as i32;
        let left_client = pad_px + (dst_w - fw) / 2;
        let top_client = top_px + pad_px + (dst_h - fh) / 2;
        self.thumb_box_lpx = [
            left_client as f32 / scale,
            top_client as f32 / scale,
            fw as f32 / scale,
            fh as f32 / scale,
        ];

        // DWM destination coordinates are relative to the window's outer rect, whereas GPUI uses client coordinates.
        let (ox, oy) = rf_win::dock::panel::client_origin_in_window(self.hwnd);

        // If actively dragging a crop region, live-clip DWM to the exact dragged sub-rectangle so
        // the user literally sees the selected region brightly isolated against the dimmed GPUI backdrop!
        let (rc_src, rc_dst, opacity) = if self.crop_mode
            && let (Some(a), Some(b)) = (self.drag_start, self.drag_now)
            && let Some([nx0, ny0, nx1, ny1]) = drag_to_crop_norm((f32::from(a.x), f32::from(a.y)), (f32::from(b.x), f32::from(b.y)), self.thumb_box_lpx)
        {
            let bw = (base_src.right - base_src.left).max(1) as f32;
            let bh = (base_src.bottom - base_src.top).max(1) as f32;
            let drag_src = RECT {
                left: (base_src.left + (nx0 * bw).round() as i32).clamp(0, src_sz.cx - 1),
                top: (base_src.top + (ny0 * bh).round() as i32).clamp(0, src_sz.cy - 1),
                right: (base_src.left + (nx1 * bw).round() as i32).clamp(1, src_sz.cx),
                bottom: (base_src.top + (ny1 * bh).round() as i32).clamp(1, src_sz.cy),
            };
            let dl = left_client + (nx0 * fw as f32).round() as i32;
            let dt = top_client + (ny0 * fh as f32).round() as i32;
            let dr = left_client + (nx1 * fw as f32).round() as i32;
            let db = top_client + (ny1 * fh as f32).round() as i32;
            (
                drag_src,
                RECT { left: dl + ox, top: dt + oy, right: dr.max(dl + 8) + ox, bottom: db.max(dt + 8) + oy },
                255u8,
            )
        } else {
            let alpha = if self.crop_mode {
                // Slightly dim the preview while waiting for crop drag so the crop banner/mode is unmistakable.
                ((u32::from(rf_win::win_pin::pct_to_alpha(self.opacity_pct)) * 82) / 100) as u8
            } else {
                rf_win::win_pin::pct_to_alpha(self.opacity_pct)
            };
            (
                base_src,
                RECT {
                    left: left_client + ox,
                    top: top_client + oy,
                    right: left_client + fw + ox,
                    bottom: top_client + fh + oy,
                },
                alpha,
            )
        };

        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: rc_dst,
            rcSource: rc_src,
            opacity,
            fVisible: true.into(),
            fSourceClientAreaOnly: true.into(),
        };
        let _ = unsafe { DwmUpdateThumbnailProperties(self.thumb, &props) };
    }

    fn apply_crop_drag(&mut self) {
        let (Some(a), Some(b)) = (self.drag_start.take(), self.drag_now.take()) else {
            self.crop_mode = false;
            return;
        };
        if let Some([nx0, ny0, nx1, ny1]) = drag_to_crop_norm((f32::from(a.x), f32::from(a.y)), (f32::from(b.x), f32::from(b.y)), self.thumb_box_lpx) {
            self.crop = self.crop.compose(nx0, ny0, nx1, ny1);
        }
        self.crop_mode = false;
    }
}

impl Render for PipView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        if crate::glass::shown(self.hwnd) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            if self.hwnd != 0 {
                rf_win::window::set_dark_mode(self.hwnd, p.dark);
            }
        }
        let acrylic = crate::theme::properties_acrylic();
        if self.acrylic_seen != acrylic {
            self.acrylic_seen = acrylic;
            window.set_background_appearance(crate::theme::properties_material());
        }
        self.glass.sync(
            crate::theme::window_glass(),
            p.dark,
            crate::theme::properties_material(),
            window,
            cx,
            |v: &mut PipView| &mut v.glass,
        );
        self.sync_thumbnail(window);
        window.set_window_title(&self.title);

        let cropped = self.crop.is_cropped();
        let crop_mode = self.crop_mode;
        let opacity = self.opacity_pct;
        let src = self.source_hwnd;

        // Visible bright accent outline rendered right around the live-clipped DWM drag box
        // (since the DWM thumbnail is clipped inside [l, t, r, b], a 2 px border *outside* the box
        // stays 100% visible around the live cropped region!).
        let crop_frame = if crop_mode
            && let (Some(a), Some(b)) = (self.drag_start, self.drag_now)
            && let Some([nx0, ny0, nx1, ny1]) = drag_to_crop_norm((f32::from(a.x), f32::from(a.y)), (f32::from(b.x), f32::from(b.y)), self.thumb_box_lpx)
        {
            let [bl, bt, bw, bh] = self.thumb_box_lpx;
            let l = bl + nx0 * bw;
            let t = bt + ny0 * bh;
            let w = (nx1 - nx0) * bw;
            let h = (ny1 - ny0) * bh;
            let pct_w = ((nx1 - nx0) * 100.0).round() as u32;
            let pct_h = ((ny1 - ny0) * 100.0).round() as u32;
            Some(
                div()
                    .absolute()
                    .left(px((l - 2.0).max(0.0)))
                    .top(px((t - HEADER_H - 2.0).max(0.0)))
                    .w(px(w + 4.0))
                    .h(px(h + 4.0))
                    .rounded(px(4.))
                    .border_2()
                    .border_color(p.accent)
                    .child(
                        div()
                            .absolute()
                            .top(px(-22.))
                            .left_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(4.))
                            .bg(p.accent)
                            .text_size(px(10.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gpui::white())
                            .child(format!("{pct_w}% × {pct_h}%")),
                    ),
            )
        } else {
            None
        };

        v_flex()
            .id("pip-root")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if this.crop_mode {
                        this.crop_mode = false;
                        this.drag_start = None;
                        this.drag_now = None;
                        cx.notify();
                    } else {
                        this.close_self(window, cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                h_flex()
                    .h(px(HEADER_H))
                    .w_full()
                    .px_2()
                    .gap_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .window_control_area(WindowControlArea::Drag)
                            .child(Icon::new(L::PictureInPicture2).size(icon::XS).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::SEMIBOLD).child(self.title.clone())),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .items_center()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .id("pip-crop-btn")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(if crop_mode { p.accent } else { p.border })
                                    .bg(if crop_mode { p.accent } else { p.tile_bg })
                                    .text_xs()
                                    .text_color(if crop_mode { gpui::white() } else { p.text_secondary })
                                    .cursor_pointer()
                                    .child(if crop_mode { t!("Sürükle…") } else { t!("Kırp") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.crop_mode = !this.crop_mode;
                                        this.drag_start = None;
                                        this.drag_now = None;
                                        cx.notify();
                                    })),
                            )
                            .when(cropped, |d| {
                                d.child(
                                    div()
                                        .id("pip-reset-crop")
                                        .px_1p5()
                                        .py_0p5()
                                        .rounded(px(5.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .cursor_pointer()
                                        .child(t!("Sıfırla"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.crop = CropNorm::FULL;
                                            this.crop_mode = false;
                                            this.drag_start = None;
                                            this.drag_now = None;
                                            cx.notify();
                                        })),
                                )
                            })
                            .child(
                                div()
                                    .id("pip-opacity-btn")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.tile_bg)
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .cursor_pointer()
                                    .child(format!("{opacity}%"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.opacity_pct = match this.opacity_pct {
                                            100 => 80,
                                            80 => 60,
                                            60 => 40,
                                            _ => 100,
                                        };
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("pip-focus-btn")
                                    .size(px(22.))
                                    .rounded(px(5.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(p.text_secondary)
                                    .hover(|s| s.bg(p.tile_hover).text_color(p.text))
                                    .cursor_pointer()
                                    .child(Icon::new(L::ExternalLink).size(px(12.)))
                                    .on_click(move |_, _, cx| {
                                        cx.stop_propagation();
                                        rf_win::window::bring_to_front(src);
                                    }),
                            )
                            .child(
                                div()
                                    .id("pip-close-btn")
                                    .size(px(22.))
                                    .rounded(px(5.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(p.text_secondary)
                                    .hover(|s| s.bg(p.danger).text_color(gpui::white()))
                                    .cursor_pointer()
                                    .child(Icon::new(L::X).size(px(12.)))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.close_self(window, cx);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .id("pip-canvas")
                    .relative()
                    .flex_1()
                    .w_full()
                    .when(crop_mode, |d| {
                        d.bg(Hsla { a: 0.45, ..gpui::black() })
                            .cursor_crosshair()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                    this.drag_start = Some(ev.position);
                                    this.drag_now = Some(ev.position);
                                    cx.notify();
                                }),
                            )
                            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                                if this.drag_start.is_some() {
                                    this.drag_now = Some(ev.position);
                                    cx.notify();
                                }
                            }))
                            .on_mouse_up(
                                MouseButton::Left,
                                cx.listener(|this, ev: &MouseUpEvent, _, cx| {
                                    if this.drag_start.is_some() {
                                        this.drag_now = Some(ev.position);
                                        this.apply_crop_drag();
                                        cx.notify();
                                    }
                                }),
                            )
                    })
                    .children(crop_frame),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{CropNorm, drag_to_crop_norm};

    #[test]
    fn drag_to_crop_norm_maps_against_actual_letterboxed_thumbnail_box() {
        // 400x200 thumbnail centered inside a 460x300 window (left=30, top=60)
        let box_rect = [30.0, 60.0, 400.0, 200.0];
        let got = drag_to_crop_norm((130.0, 110.0), (330.0, 210.0), box_rect).unwrap();
        assert!((got[0] - 0.25).abs() < 1e-4);
        assert!((got[1] - 0.25).abs() < 1e-4);
        assert!((got[2] - 0.75).abs() < 1e-4);
        assert!((got[3] - 0.75).abs() < 1e-4);
        // Tiny accidental clicks are ignored
        assert!(drag_to_crop_norm((100.0, 100.0), (105.0, 105.0), box_rect).is_none());
        // Composing a second crop refines cleanly inside the first crop
        let c1 = CropNorm::FULL.compose(got[0], got[1], got[2], got[3]);
        let c2 = c1.compose(0.5, 0.0, 1.0, 0.5);
        assert!((c2.x0 - 0.5).abs() < 1e-4 && (c2.x1 - 0.75).abs() < 1e-4);
        assert!((c2.y0 - 0.25).abs() < 1e-4 && (c2.y1 - 0.5).abs() < 1e-4);
    }
}
