//! Live Region Picture-in-Picture (`Win+Ctrl+P`) — always-on-top HyperGlass mini-window backed by
//! zero-copy hardware `DwmRegisterThumbnail`, with interactive sub-region cropping (`rcSource`),
//! live opacity stepping, click-to-focus source window, and auto-close when the source exits.

use std::time::Duration;

use gpui::*;
use rf_ui::tokens::{caption, icon, space};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowTextW, HWND_TOPMOST, IsWindow, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
};

use crate::t;
use crate::theme::Palette;

const HEADER_H: f32 = 32.0;

struct ActivePip {
    window: AnyWindowHandle,
    source_hwnd: isize,
}
impl Global for ActivePip {}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<ActivePip>().is_some()
}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActivePip>().map(|a| a.window) else { return };
    cx.remove_global::<ActivePip>();
    let _ = active.update(cx, |_, window, _| window.remove_window());
}

/// Toggles Live Region PiP targeting the current foreground manageable window.
pub fn toggle_for_foreground(cx: &mut App) {
    let fg = rf_win::dock::foreground_root();
    if let Some(active) = cx.try_global::<ActivePip>() {
        if fg == 0 || active.source_hwnd == fg || rf_win::switcher::is_shell_window(fg) {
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

pub fn open_for(source_hwnd: isize, cx: &mut App) {
    close(cx);
    if source_hwnd == 0 || !unsafe { IsWindow(Some(HWND(source_hwnd as *mut _))) }.as_bool() {
        return;
    }
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(440.), px(290.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(240.), px(160.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    let title = read_title(source_hwnd);
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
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
        Ok((win, _)) => {
            cx.set_global(ActivePip { window: win, source_hwnd });
        }
        Err(e) => log::warn!("pip: could not open PiP window: {e:#}"),
    }
}

/// Normalized sub-region crop `[x0, y0, x1, y1]` in `0.0..=1.0`.
#[derive(Clone, Copy, Debug)]
struct CropNorm {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl CropNorm {
    const FULL: Self = Self { x0: 0.0, y0: 0.0, x1: 1.0, y1: 1.0 };

    fn is_cropped(self) -> bool {
        self.x0 > 0.01 || self.y0 > 0.01 || self.x1 < 0.99 || self.y1 < 0.99
    }
}

struct PipView {
    hwnd: isize,
    source_hwnd: isize,
    title: String,
    thumb: isize,
    opacity_pct: u8,
    crop: CropNorm,
    crop_mode: bool,
    drag_start: Option<Point<Pixels>>,
    drag_now: Option<Point<Pixels>>,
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
                cx.background_executor().timer(Duration::from_millis(500)).await;
                let alive = unsafe { IsWindow(Some(HWND(source_hwnd as *mut _))) }.as_bool();
                if !alive {
                    let _ = this.update(cx, |_, cx| {
                        cx.defer(|cx| close(cx));
                    });
                    break;
                }
            }
        });
        Self {
            hwnd,
            source_hwnd,
            title,
            thumb,
            opacity_pct: 100,
            crop: CropNorm::FULL,
            crop_mode: false,
            drag_start: None,
            drag_now: None,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _watch: watch,
        }
    }

    fn sync_thumbnail(&self, window: &Window) {
        if self.thumb == 0 {
            return;
        }
        let scale = window.scale_factor().max(1.0);
        let vp = window.viewport_size();
        let top_px = (HEADER_H * scale).round() as i32;
        let pad_px = (4.0 * scale).round() as i32;
        let dst_w = ((f32::from(vp.width) * scale).round() as i32 - pad_px * 2).max(16);
        let dst_h = ((f32::from(vp.height) * scale).round() as i32 - top_px - pad_px).max(16);

        let Ok(src_sz) = (unsafe { DwmQueryThumbnailSourceSize(self.thumb) }) else {
            return;
        };
        if src_sz.cx <= 0 || src_sz.cy <= 0 {
            return;
        }
        let sx0 = (src_sz.cx as f32 * self.crop.x0).round() as i32;
        let sy0 = (src_sz.cy as f32 * self.crop.y0).round() as i32;
        let sx1 = (src_sz.cx as f32 * self.crop.x1).round().max((sx0 + 16) as f32) as i32;
        let sy1 = (src_sz.cy as f32 * self.crop.y1).round().max((sy0 + 16) as f32) as i32;
        let rc_src = RECT {
            left: sx0.clamp(0, src_sz.cx - 1),
            top: sy0.clamp(0, src_sz.cy - 1),
            right: sx1.clamp(1, src_sz.cx),
            bottom: sy1.clamp(1, src_sz.cy),
        };
        let src_w = (rc_src.right - rc_src.left).max(1) as f32;
        let src_h = (rc_src.bottom - rc_src.top).max(1) as f32;

        // Aspect-fit cropped source inside destination box.
        let fit = (dst_w as f32 / src_w).min(dst_h as f32 / src_h);
        let fw = (src_w * fit).round() as i32;
        let fh = (src_h * fit).round() as i32;
        let left = pad_px + (dst_w - fw) / 2;
        let top = top_px + (dst_h - fh) / 2;
        let rc_dst = RECT { left, top, right: left + fw, bottom: top + fh };
        let alpha = rf_win::win_pin::pct_to_alpha(self.opacity_pct);
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_RECTSOURCE
                | DWM_TNP_OPACITY
                | DWM_TNP_VISIBLE
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: rc_dst,
            rcSource: rc_src,
            opacity: alpha,
            fVisible: true.into(),
            fSourceClientAreaOnly: true.into(),
        };
        let _ = unsafe { DwmUpdateThumbnailProperties(self.thumb, &props) };
    }

    fn apply_crop_drag(&mut self, window: &Window) {
        let (Some(a), Some(b)) = (self.drag_start.take(), self.drag_now.take()) else { return };
        let vp = window.viewport_size();
        let avail_w = (f32::from(vp.width) - 8.0).max(1.0);
        let avail_h = (f32::from(vp.height) - HEADER_H - 4.0).max(1.0);
        let x0 = ((f32::from(a.x).min(f32::from(b.x)) - 4.0) / avail_w).clamp(0.0, 1.0);
        let x1 = ((f32::from(a.x).max(f32::from(b.x)) - 4.0) / avail_w).clamp(0.0, 1.0);
        let y0 = ((f32::from(a.y).min(f32::from(b.y)) - HEADER_H) / avail_h).clamp(0.0, 1.0);
        let y1 = ((f32::from(a.y).max(f32::from(b.y)) - HEADER_H) / avail_h).clamp(0.0, 1.0);
        if (x1 - x0) >= 0.08 && (y1 - y0) >= 0.08 {
            // Compose crop onto current sub-region so successive crops refine cleanly.
            let cw = self.crop.x1 - self.crop.x0;
            let ch = self.crop.y1 - self.crop.y0;
            self.crop = CropNorm {
                x0: self.crop.x0 + x0 * cw,
                y0: self.crop.y0 + y0 * ch,
                x1: self.crop.x0 + x1 * cw,
                y1: self.crop.y0 + y1 * ch,
            };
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

        let bar_w = (window.viewport_size().width - caption::START - caption::BUTTON * 3. - space::MD.to_pixels(window.rem_size())).max(caption::MIN_TITLE);
        let cropped = self.crop.is_cropped();
        let crop_mode = self.crop_mode;
        let opacity = self.opacity_pct;
        let src = self.source_hwnd;

        let crop_box = if crop_mode
            && let (Some(a), Some(b)) = (self.drag_start, self.drag_now)
        {
            let l = f32::from(a.x).min(f32::from(b.x));
            let t = f32::from(a.y).min(f32::from(b.y)).max(HEADER_H);
            let w = (f32::from(a.x) - f32::from(b.x)).abs();
            let h = (f32::from(a.y) - f32::from(b.y)).abs();
            Some(
                div()
                    .absolute()
                    .left(px(l))
                    .top(px(t - HEADER_H))
                    .w(px(w))
                    .h(px(h))
                    .border_2()
                    .border_color(p.accent)
                    .bg(Hsla { a: 0.16, ..p.accent }),
            )
        } else {
            None
        };

        v_flex()
            .id("pip-root")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .child(
                h_flex()
                    .h(px(HEADER_H))
                    .w_full()
                    .px_2()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .w(bar_w.min(px(220.)))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .window_control_area(WindowControlArea::Drag)
                            .child(Icon::new(L::PictureInPicture2).size(icon::XS).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().text_xs().font_weight(FontWeight::SEMIBOLD).child(self.title.clone())),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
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
                                            this.crop = CropNorm::FULL;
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
                                    .on_click(move |_, _, _| {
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
                                    .on_click(|_, _, cx| close(cx)),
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
                        d.cursor_crosshair()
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
                                cx.listener(|this, ev: &MouseUpEvent, window, cx| {
                                    if this.drag_start.is_some() {
                                        this.drag_now = Some(ev.position);
                                        this.apply_crop_drag(window);
                                        cx.notify();
                                    }
                                }),
                            )
                    })
                    .children(crop_box),
            )
    }
}
