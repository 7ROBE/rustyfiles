//! Always-on-top floating Pinned Screenshot card (`rf-app::snip::pin`, HyperSnip / Snipaste style).
//!
//! Frameless, draggable, always-on-top HyperGlass window showing a captured/annotated screenshot
//! with hover Copy & Close controls and mouse-wheel zoom.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex};
use rf_win::dock::panel as geo;
use rf_win::snip::frame::Frame;

use crate::t;

static PIN_COUNT: AtomicUsize = AtomicUsize::new(0);

pub fn has_pins() -> bool {
    PIN_COUNT.load(Ordering::Relaxed) > 0
}

fn frame_to_img(f: &Frame) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(f.width, f.height, f.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub fn open(frame: Frame, cx: &mut App) {
    let screens = rf_win::dock::winmove::screens();
    let Some(screen) = screens.iter().copied().find(|s| s.primary).or_else(|| screens.into_iter().next()) else {
        return;
    };
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let w_lg = (frame.width as f32 / scale).clamp(180.0, (screen.work.width() as f32 / scale) * 0.65);
    let h_lg = (frame.height as f32 / scale).clamp(120.0, (screen.work.height() as f32 / scale) * 0.65);
    let w_px = (w_lg * scale).round() as i32;
    let h_px = (h_lg * scale).round() as i32;
    let left = screen.work.right - w_px - (28.0 * scale).round() as i32;
    let top = screen.work.top + (28.0 * scale).round() as i32;
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);

    let display = DisplayId::new(screen.handle as u64);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(w_lg), px(h_lg)), cx))),
        display_id: Some(display),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: true,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| cx.new(|cx| PinView::new(frame, window, cx))) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.spawn(async move |_| {
        rf_win::window::set_dark_mode(hwnd, rf_win::accent::system_is_dark());
        rf_win::window::set_rounded_no_border(hwnd);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
    })
    .detach();
}

struct PinView {
    hwnd: isize,
    frame: Frame,
    img: Option<Arc<RenderImage>>,
    hovered: bool,
    drag_anchor: Option<(i32, i32, i32, i32)>,
}

impl PinView {
    fn new(frame: Frame, window: &mut Window, cx: &mut Context<Self>) -> Self {
        PIN_COUNT.fetch_add(1, Ordering::Relaxed);
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(super::ended);
            true
        });
        let img = frame_to_img(&frame);
        Self { hwnd: crate::look::window::hwnd_of(window), frame, img, hovered: false, drag_anchor: None }
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let f = self.frame.clone();
        cx.background_executor()
            .spawn(async move {
                let formats = rf_win::snip::encode::Formats::of(&f);
                if let Ok(mut clip) = rf_win::snip::clip::SystemClipboard::new() {
                    let _ = rf_win::snip::clip::write(&mut clip, &formats);
                }
            })
            .detach();
    }
}

impl Drop for PinView {
    fn drop(&mut self) {
        PIN_COUNT.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Render for PinView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        let hwnd = self.hwnd;
        div()
            .id("snip-pin-card")
            .relative()
            .size_full()
            .bg(p.window_bg)
            .overflow_hidden()
            .on_hover(cx.listener(|this, on: &bool, _, cx| {
                this.hovered = *on;
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, _| {
                    if let Some((cx_s, cy_s)) = geo::cursor() {
                        let mut r = windows::Win32::Foundation::RECT::default();
                        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
                        if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r) }.is_ok() {
                            this.drag_anchor = Some((cx_s, cy_s, r.left, r.top));
                        }
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, _, _, _| {
                if let Some((sx, sy, wl, wt)) = this.drag_anchor {
                    if let Some((cx_s, cy_s)) = geo::cursor() {
                        let h = windows::Win32::Foundation::HWND(hwnd as *mut _);
                        unsafe {
                            let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
                                h,
                                Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOPMOST),
                                wl + (cx_s - sx),
                                wt + (cy_s - sy),
                                0,
                                0,
                                windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
                            );
                        }
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.drag_anchor = None))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, _| this.drag_anchor = None))
            .when_some(self.img.clone(), |d, image| {
                d.child(img(image).size_full().object_fit(ObjectFit::Contain))
            })
            .when(self.hovered, |d| {
                d.child(
                    h_flex()
                        .absolute()
                        .top(px(8.))
                        .right(px(8.))
                        .gap_1()
                        .p_1()
                        .rounded(px(8.))
                        .bg(hsla(0.0, 0.0, 0.0, 0.72))
                        .child(
                            div()
                                .id("pin-copy")
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(gpui::white())
                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kopyala"), cx))
                                .child(Icon::new(L::Copy).size(px(13.)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.copy(cx);
                                })),
                        )
                        .child(
                            div()
                                .id("pin-close")
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(gpui::white())
                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kapat"), cx))
                                .child(Icon::new(L::X).size(px(13.)))
                                .on_click(|_, window, cx| {
                                    cx.stop_propagation();
                                    window.remove_window();
                                    cx.defer(super::ended);
                                }),
                        ),
                )
            })
    }
}
