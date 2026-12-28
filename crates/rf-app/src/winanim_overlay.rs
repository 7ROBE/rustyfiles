//! Pure-Rust GPU Window Animations Overlay (`rf-app`, `windows-animations` parity, zero DLL injection).
//!
//! Zero-idle lifecycle:
//! - Listens to `rf_win::winanim` via an async wakeup channel (0% idle CPU/GPU/RAM).
//! - Opens a transparent, click-through (`WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`) GPUI GPU window
//!   for the exact transition duration (180–420 ms), animates at native display refresh rate via
//!   `window.request_animation_frame()`, and destroys the window the instant `t >= 1.0`.
//! - Supports Genie, Scale, Slide, Swell (Minimize/Restore), ScaleFade, Slide, Square Shatter,
//!   Thanos Dissolve, Retro TV Off, Cyber Glitch, Pixel Melt (Open/Close/Hide-to-Tray), and
//!   Workspace Slide/Fade transitions.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use gpui::*;
use rf_win::dock::panel as geo;
use rf_win::winanim::{AnimEvent, AnimKind, AnimSnapshot, MinimizeStyle, OpenCloseStyle, WorkspaceStyle};

use crate::theme::Palette as ThemePalette;

static WATCHER_INIT: AtomicBool = AtomicBool::new(false);

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a.clamp(0.0, 1.0);
    c
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 }
}

/// Deterministic pseudo-random float in `0.0..1.0` for shard / dust / glitch / melt physics. Pure.
fn hash_f32(seed: u32) -> f32 {
    let mut x = seed.wrapping_mul(0x9E37_79B9);
    x ^= x >> 16;
    x = x.wrapping_mul(0x85EB_CA6B);
    x ^= x >> 13;
    ((x & 0x00FF_FFFF) as f32) / (0x0100_0000 as f32)
}

fn snapshot_to_image(snap: &AnimSnapshot) -> Option<Arc<RenderImage>> {
    // GPUI RenderImage expects BGRA (RgbaImage passed to Frame::new with BGRA channel swap in Win/D3D11)
    let mut bgra = snap.rgba.clone();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    let buf = image::RgbaImage::from_raw(snap.width, snap.height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// Starts the zero-idle GPU animation listener once inside the Dock/Shell process.
pub fn init_watcher(cx: &mut App) {
    if WATCHER_INIT.swap(true, Ordering::SeqCst) {
        return;
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::winanim::set_listener(Arc::new(move || {
        let _ = tx.unbounded_send(());
    }));
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while rx.next().await.is_some() {
            while rx.try_recv().is_ok() {}
            let events = rf_win::winanim::take_pending();
            for ev in events {
                let _ = cx.update(|cx| spawn_overlay(ev, cx));
            }
        }
    })
    .detach();
}

struct ActiveAnimOverlay {
    handle: WindowHandle<AnimOverlayView>,
}
impl Global for ActiveAnimOverlay {}

fn spawn_overlay(ev: AnimEvent, cx: &mut App) {
    // Replace any older still-running overlay cleanly so rapid window actions stay snappy and bounded to 1 window.
    if let Some(old) = cx.try_global::<ActiveAnimOverlay>().map(|a| a.handle) {
        cx.remove_global::<ActiveAnimOverlay>();
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }

    let dark = rf_win::accent::system_is_dark();
    let image = ev.snapshot.as_ref().and_then(snapshot_to_image);
    let mon_rect = rf_win::dock::Rect::new(
        ev.monitor_rect.left,
        ev.monitor_rect.top,
        ev.monitor_rect.right,
        ev.monitor_rect.bottom,
    );
    let scale = ev.scale.max(1.0);
    let w_lg = ev.monitor_rect.width() as f32 / scale;
    let h_lg = ev.monitor_rect.height() as f32 / scale;
    let display = DisplayId::new(ev.monitor_handle as u64);

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(w_lg), px(h_lg)), cx))),
        display_id: Some(display),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        inactive_frame_interval: None,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |_, cx| {
        cx.new(|_| AnimOverlayView {
            ev,
            image,
            dark,
            started: Instant::now(),
            finished: false,
        })
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)) else { return };
    rf_win::window::set_click_through(hwnd);
    rf_win::window::answer_no_activate(hwnd);
    rf_win::switcher::mark_shell_window(hwnd);
    cx.set_global(ActiveAnimOverlay { handle });

    cx.spawn(async move |_| {
        geo::show_at(hwnd, mon_rect);
        geo::show_at(hwnd, mon_rect);
    })
    .detach();
}

struct AnimOverlayView {
    ev: AnimEvent,
    image: Option<Arc<RenderImage>>,
    dark: bool,
    started: Instant,
    finished: bool,
}

impl AnimOverlayView {
    fn win_local_rect(&self) -> (f32, f32, f32, f32) {
        let s = self.ev.scale.max(1.0);
        let x = (self.ev.window_rect.left - self.ev.monitor_rect.left) as f32 / s;
        let y = (self.ev.window_rect.top - self.ev.monitor_rect.top) as f32 / s;
        let w = (self.ev.window_rect.width() as f32 / s).max(80.0);
        let h = (self.ev.window_rect.height() as f32 / s).max(60.0);
        (x, y, w, h)
    }

    fn dock_local_point(&self) -> (f32, f32) {
        let s = self.ev.scale.max(1.0);
        let x = (self.ev.dock_target.0 - self.ev.monitor_rect.left) as f32 / s;
        let y = (self.ev.dock_target.1 - self.ev.monitor_rect.top) as f32 / s;
        (x, y)
    }

    fn render_surface(&self, w: f32, h: f32, opacity: f32, radius: f32, theme: &ThemePalette) -> AnyElement {
        let border = if self.dark { with_alpha(gpui::white(), 0.24 * opacity) } else { with_alpha(gpui::black(), 0.20 * opacity) };
        if let Some(img) = self.image.clone() {
            div()
                .w(px(w))
                .h(px(h))
                .rounded(px(radius))
                .overflow_hidden()
                .opacity(opacity.clamp(0.0, 1.0))
                .border_1()
                .border_color(border)
                .child(gpui::img(img).size_full())
                .into_any_element()
        } else {
            let fill = if self.dark { with_alpha(rgb(0x1E222A).into(), 0.78 * opacity) } else { with_alpha(rgb(0xF2F5FA).into(), 0.82 * opacity) };
            div()
                .w(px(w))
                .h(px(h))
                .rounded(px(radius))
                .bg(fill)
                .border_1()
                .border_color(with_alpha(theme.accent, 0.55 * opacity))
                .into_any_element()
        }
    }

    fn render_genie(&self, t: f32, reverse: bool, theme: &ThemePalette) -> AnyElement {
        let p = ease_in_out_cubic(if reverse { 1.0 - t } else { t });
        let (wx, wy, ww, wh) = self.win_local_rect();
        let (dx, dy) = self.dock_local_point();
        let strips: usize = 14;
        let mut root = div().relative().size_full();
        let target_w = (ww * 0.08).clamp(24.0, 56.0);

        for i in 0..strips {
            let frac = i as f32 / (strips - 1) as f32; // 0 = top, 1 = bottom
            // Bottom strips enter the funnel earlier than top strips (authentic macOS Genie wave)
            let local_p = ((p * 1.45) - (1.0 - frac) * 0.45).clamp(0.0, 1.0);
            let pinch = ease_in_out_cubic(local_p);
            let strip_w = ww + (target_w - ww) * pinch;
            let orig_cx = wx + ww * 0.5;
            let strip_cx = orig_cx + (dx - orig_cx) * pinch;
            let orig_y = wy + frac * wh;
            let strip_y = orig_y + (dy - orig_y) * (p * (0.45 + 0.55 * frac));
            let strip_h = (wh / strips as f32) * (1.0 - 0.55 * p) + 1.5;
            let alpha = (1.0 - local_p * 0.85) * (1.0 - p * 0.25);

            let tint = if self.dark {
                with_alpha(theme.accent, 0.14 + 0.20 * pinch)
            } else {
                with_alpha(theme.accent, 0.16 + 0.22 * pinch)
            };
            let bg = if self.dark {
                with_alpha(rgb(0x202630).into(), 0.72 * alpha)
            } else {
                with_alpha(rgb(0xEFF3F9).into(), 0.78 * alpha)
            };
            root = root.child(
                div()
                    .absolute()
                    .left(px(strip_cx - strip_w * 0.5))
                    .top(px(strip_y))
                    .w(px(strip_w.max(6.0)))
                    .h(px(strip_h.max(2.0)))
                    .rounded(px(4.0))
                    .bg(bg)
                    .border_1()
                    .border_color(tint),
            );
        }
        // Subtle fading image core during the first half of the funnel so the window's content stays recognizable
        if let Some(img) = self.image.clone() {
            let img_a = (1.0 - p * 1.35).clamp(0.0, 0.85);
            if img_a > 0.02 {
                let sw = ww * (1.0 - p * 0.75);
                let sh = wh * (1.0 - p * 0.75);
                let cx = (wx + ww * 0.5) + (dx - (wx + ww * 0.5)) * p;
                let cy = (wy + wh * 0.5) + (dy - (wy + wh * 0.5)) * p;
                root = root.child(
                    div()
                        .absolute()
                        .left(px(cx - sw * 0.5))
                        .top(px(cy - sh * 0.5))
                        .w(px(sw.max(16.0)))
                        .h(px(sh.max(12.0)))
                        .rounded(px(10.0))
                        .overflow_hidden()
                        .opacity(img_a)
                        .child(gpui::img(img).size_full()),
                );
            }
        }
        root.into_any_element()
    }

    fn render_scale_or_slide(&self, t: f32, closing: bool, slide_only: bool, swell: bool, toward_dock: bool, theme: &ThemePalette) -> AnyElement {
        let p = ease_out_cubic(t);
        let (wx, wy, ww, wh) = self.win_local_rect();
        let (dx, dy) = self.dock_local_point();

        let (scale, alpha, ox, oy) = if slide_only {
            let dy_shift = if closing { p * 72.0 } else { (1.0 - p) * 56.0 };
            let a = if closing { 1.0 - p } else { p };
            (1.0, a, 0.0, dy_shift)
        } else if swell {
            let s = if closing {
                if p < 0.25 { 1.0 + p * 0.20 } else { (1.05 * (1.0 - (p - 0.25) / 0.75)).max(0.08) }
            } else {
                0.82 + 0.18 * p + (p * std::f32::consts::PI).sin() * 0.04
            };
            let a = if closing { 1.0 - p } else { p };
            (s, a, 0.0, 0.0)
        } else {
            let s = if closing {
                if toward_dock { 1.0 - 0.82 * p } else { 1.0 - 0.12 * p }
            } else if toward_dock {
                0.18 + 0.82 * p
            } else {
                0.90 + 0.10 * p
            };
            let a = if closing { 1.0 - p } else { p };
            let (tx, ty) = if toward_dock {
                let k = if closing { p } else { 1.0 - p };
                ((dx - (wx + ww * 0.5)) * k, (dy - (wy + wh * 0.5)) * k)
            } else {
                (0.0, 0.0)
            };
            (s, a, tx, ty)
        };

        let sw = (ww * scale).max(12.0);
        let sh = (wh * scale).max(12.0);
        let cx = wx + ww * 0.5 + ox;
        let cy = wy + wh * 0.5 + oy;

        div()
            .relative()
            .size_full()
            .child(
                div()
                    .absolute()
                    .left(px(cx - sw * 0.5))
                    .top(px(cy - sh * 0.5))
                    .child(self.render_surface(sw, sh, alpha, 10.0, theme)),
            )
            .into_any_element()
    }

    fn render_square_shatter(&self, t: f32, theme: &ThemePalette) -> AnyElement {
        let p = ease_out_cubic(t);
        let (wx, wy, ww, wh) = self.win_local_rect();
        let (cols, rows) = (7usize, 5usize);
        let cw = ww / cols as f32;
        let ch = wh / rows as f32;
        let mut root = div().relative().size_full();

        for r in 0..rows {
            for c in 0..cols {
                let idx = (r * cols + c) as u32 + 17;
                let nx = (c as f32 + 0.5) / cols as f32 - 0.5;
                let ny = (r as f32 + 0.5) / rows as f32 - 0.5;
                let jitter_x = (hash_f32(idx * 3) - 0.5) * 90.0;
                let jitter_y = (hash_f32(idx * 7) - 0.5) * 70.0;
                let vx = nx * 240.0 + jitter_x;
                let vy = ny * 180.0 + jitter_y - 40.0;
                let gravity = 320.0 * p * p;
                let x = wx + c as f32 * cw + vx * p;
                let y = wy + r as f32 * ch + vy * p + gravity;
                let shrink = (1.0 - p * 0.55).max(0.15);
                let alpha = (1.0 - p * 1.05).clamp(0.0, 1.0);
                let bg = if self.dark {
                    with_alpha(rgb(0x28303D).into(), 0.82 * alpha)
                } else {
                    with_alpha(rgb(0xE8EEF6).into(), 0.86 * alpha)
                };
                root = root.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px((cw * shrink - 2.0).max(4.0)))
                        .h(px((ch * shrink - 2.0).max(4.0)))
                        .rounded(px(3.0))
                        .bg(bg)
                        .border_1()
                        .border_color(with_alpha(theme.accent, 0.50 * alpha)),
                );
            }
        }
        root.into_any_element()
    }

    fn render_thanos_dissolve(&self, t: f32, theme: &ThemePalette) -> AnyElement {
        let (wx, wy, ww, wh) = self.win_local_rect();
        let (cols, rows) = (10usize, 7usize);
        let cw = ww / cols as f32;
        let ch = wh / rows as f32;
        let mut root = div().relative().size_full();

        for r in 0..rows {
            for c in 0..cols {
                let idx = (r * cols + c) as u32 + 101;
                // Diagonal wave sweeps from top-left to bottom-right
                let diag = (c as f32 / cols as f32 * 0.65) + (r as f32 / rows as f32 * 0.35);
                let local = ((t * 1.55) - diag * 0.55).clamp(0.0, 1.0);
                let drift = ease_in_out_cubic(local);
                let dx = (60.0 + hash_f32(idx * 5) * 140.0) * drift;
                let dy = -(30.0 + hash_f32(idx * 11) * 110.0) * drift;
                let size_k = (1.0 - drift * 0.72).max(0.12);
                let alpha = (1.0 - drift * 1.1).clamp(0.0, 1.0);
                if alpha <= 0.01 {
                    continue;
                }
                let dust_col = if drift > 0.25 {
                    with_alpha(theme.accent, 0.65 * alpha)
                } else if self.dark {
                    with_alpha(rgb(0x2A2D36).into(), 0.78 * alpha)
                } else {
                    with_alpha(rgb(0xE6E9F0).into(), 0.80 * alpha)
                };
                root = root.child(
                    div()
                        .absolute()
                        .left(px(wx + c as f32 * cw + dx))
                        .top(px(wy + r as f32 * ch + dy))
                        .w(px((cw * size_k).max(3.0)))
                        .h(px((ch * size_k).max(3.0)))
                        .rounded_full()
                        .bg(dust_col),
                );
            }
        }
        root.into_any_element()
    }

    fn render_retro_tv_off(&self, t: f32, theme: &ThemePalette) -> AnyElement {
        let (wx, wy, ww, wh) = self.win_local_rect();
        let cx = wx + ww * 0.5;
        let cy = wy + wh * 0.5;
        let (cur_w, cur_h, glow_alpha) = if t < 0.55 {
            let p = ease_in_out_cubic(t / 0.55);
            let h = (wh * (1.0 - p)).max(3.0);
            let w = ww * (1.0 + p * 0.06);
            (w, h, 0.45 + 0.55 * p)
        } else {
            let p = ease_out_cubic((t - 0.55) / 0.45);
            let w = (ww * 1.06 * (1.0 - p)).max(4.0);
            let h = (3.0 * (1.0 - p * 0.6)).max(2.0);
            (w, h, 1.0 - p)
        };
        let flash = with_alpha(gpui::white(), glow_alpha);
        div()
            .relative()
            .size_full()
            .child(
                div()
                    .absolute()
                    .left(px(cx - cur_w * 0.5))
                    .top(px(cy - cur_h * 0.5))
                    .w(px(cur_w))
                    .h(px(cur_h))
                    .rounded(px(4.0))
                    .bg(if t < 0.40 { with_alpha(theme.accent, 0.35 * glow_alpha) } else { flash })
                    .border_1()
                    .border_color(flash),
            )
            .into_any_element()
    }

    fn render_cyber_glitch(&self, t: f32) -> AnyElement {
        let (wx, wy, ww, wh) = self.win_local_rect();
        let slices: usize = 8;
        let sh = wh / slices as f32;
        let alpha = (1.0 - t * 1.05).clamp(0.0, 1.0);
        let tick = (t * 24.0) as u32;
        let mut root = div().relative().size_full();

        for i in 0..slices {
            let seed = tick.wrapping_mul(31).wrapping_add(i as u32 * 13);
            let shift = (hash_f32(seed) - 0.5) * 90.0 * t;
            let split = 8.0 + 18.0 * t;
            let y = wy + i as f32 * sh;
            // Cyan chromatic channel
            root = root.child(
                div()
                    .absolute()
                    .left(px(wx + shift - split))
                    .top(px(y))
                    .w(px(ww))
                    .h(px((sh - 2.0).max(4.0)))
                    .bg(with_alpha(rgb(0x00F0FF).into(), 0.32 * alpha)),
            );
            // Magenta chromatic channel
            root = root.child(
                div()
                    .absolute()
                    .left(px(wx + shift + split))
                    .top(px(y))
                    .w(px(ww))
                    .h(px((sh - 2.0).max(4.0)))
                    .bg(with_alpha(rgb(0xFF007A).into(), 0.32 * alpha)),
            );
        }
        root.into_any_element()
    }

    fn render_pixel_melt(&self, t: f32, theme: &ThemePalette) -> AnyElement {
        let (wx, wy, ww, wh) = self.win_local_rect();
        let cols: usize = 12;
        let cw = ww / cols as f32;
        let mut root = div().relative().size_full();

        for c in 0..cols {
            let speed = 0.65 + hash_f32(c as u32 * 19 + 5) * 0.95;
            let local = (t * speed).clamp(0.0, 1.0);
            let drop_y = ease_in_out_cubic(local) * (wh * 0.85 + 140.0);
            let alpha = (1.0 - local).clamp(0.0, 1.0);
            let bg = if self.dark {
                with_alpha(rgb(0x232934).into(), 0.78 * alpha)
            } else {
                with_alpha(rgb(0xE9EEF5).into(), 0.82 * alpha)
            };
            root = root.child(
                div()
                    .absolute()
                    .left(px(wx + c as f32 * cw))
                    .top(px(wy + drop_y))
                    .w(px((cw - 1.0).max(4.0)))
                    .h(px((wh * (1.0 - local * 0.35)).max(16.0)))
                    .rounded_b(px(cw * 0.45))
                    .bg(bg)
                    .border_b_2()
                    .border_color(with_alpha(theme.accent, 0.55 * alpha)),
            );
        }
        root.into_any_element()
    }

    fn render_workspace_transition(&self, t: f32, going_right: bool, theme: &ThemePalette) -> AnyElement {
        let p = ease_out_cubic(t);
        let s = self.ev.scale.max(1.0);
        let mw = self.ev.monitor_rect.width() as f32 / s;
        let mh = self.ev.monitor_rect.height() as f32 / s;

        match self.ev.workspace_style {
            WorkspaceStyle::Fade => {
                let alpha = (1.0 - p) * 0.22;
                div().size_full().bg(with_alpha(theme.accent, alpha)).into_any_element()
            }
            WorkspaceStyle::Slide => {
                // Sleek directional HyperGlass sweep across the monitor width
                let band_w = mw * 0.42;
                let x = if going_right { mw - p * (mw + band_w) } else { -band_w + p * (mw + band_w) };
                let alpha = (1.0 - (p - 0.5).abs() * 2.0).clamp(0.0, 1.0) * 0.28;
                div()
                    .relative()
                    .size_full()
                    .child(
                        div()
                            .absolute()
                            .left(px(x))
                            .top_0()
                            .w(px(band_w))
                            .h(px(mh))
                            .bg(with_alpha(theme.accent, alpha)),
                    )
                    .into_any_element()
            }
            WorkspaceStyle::Off => div().into_any_element(),
        }
    }
}

impl Render for AnimOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dur = self.ev.duration_ms.max(90) as f32;
        let t = (self.started.elapsed().as_secs_f32() * 1000.0 / dur).clamp(0.0, 1.0);
        if t >= 1.0 {
            if !self.finished {
                self.finished = true;
                cx.defer(|cx| {
                    if let Some(active) = cx.try_global::<ActiveAnimOverlay>().map(|a| a.handle) {
                        cx.remove_global::<ActiveAnimOverlay>();
                        let _ = active.update(cx, |_, window, _| window.remove_window());
                    }
                });
            }
            return div().into_any_element();
        }
        window.request_animation_frame();
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };

        match self.ev.kind {
            AnimKind::Minimize => match self.ev.minimize_style {
                MinimizeStyle::Genie => self.render_genie(t, false, &theme),
                MinimizeStyle::Scale => self.render_scale_or_slide(t, true, false, false, true, &theme),
                MinimizeStyle::Slide => self.render_scale_or_slide(t, true, true, false, false, &theme),
                MinimizeStyle::Swell => self.render_scale_or_slide(t, true, false, true, false, &theme),
                MinimizeStyle::Off => div().into_any_element(),
            },
            AnimKind::Restore => match self.ev.minimize_style {
                MinimizeStyle::Genie => self.render_genie(t, true, &theme),
                MinimizeStyle::Scale => self.render_scale_or_slide(t, false, false, false, true, &theme),
                MinimizeStyle::Slide => self.render_scale_or_slide(t, false, true, false, false, &theme),
                MinimizeStyle::Swell => self.render_scale_or_slide(t, false, false, true, false, &theme),
                MinimizeStyle::Off => div().into_any_element(),
            },
            AnimKind::Open => match self.ev.open_close_style {
                OpenCloseStyle::Slide => self.render_scale_or_slide(t, false, true, false, false, &theme),
                OpenCloseStyle::Off => div().into_any_element(),
                _ => self.render_scale_or_slide(t, false, false, false, false, &theme),
            },
            AnimKind::Close => match self.ev.open_close_style {
                OpenCloseStyle::ScaleFade => self.render_scale_or_slide(t, true, false, false, false, &theme),
                OpenCloseStyle::Slide => self.render_scale_or_slide(t, true, true, false, false, &theme),
                OpenCloseStyle::SquareShatter => self.render_square_shatter(t, &theme),
                OpenCloseStyle::ThanosDissolve => self.render_thanos_dissolve(t, &theme),
                OpenCloseStyle::RetroTvOff => self.render_retro_tv_off(t, &theme),
                OpenCloseStyle::CyberGlitch => self.render_cyber_glitch(t),
                OpenCloseStyle::PixelMelt => self.render_pixel_melt(t, &theme),
                OpenCloseStyle::Off => div().into_any_element(),
            },
            AnimKind::WorkspaceLeft => self.render_workspace_transition(t, false, &theme),
            AnimKind::WorkspaceRight => self.render_workspace_transition(t, true, &theme),
        }
    }
}
