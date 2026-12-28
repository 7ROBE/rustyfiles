//! Floating HyperGlass Screen Recording Control Pill (`rf-app::snip::record_bar`).
//!
//! Displays pulsing red REC status, live MM:SS duration, Pause/Resume, and Stop controls while
//! `rf_win::snip::record::ScreenRecorder` encodes H.264 MP4 off the UI thread. Excluded from
//! screen capture (`keep_out_of_capture`) so the pill never appears inside the recorded video.

use std::time::Duration;

use gpui::*;
use rf_core::desktop::geom::Rect;
use rf_ui::{Icon, IconName as L, h_flex};
use rf_win::dock::panel as geo;
use rf_win::snip::record::{ScreenRecorder, next_recording_path, recordings_dir};

use crate::glass_watch::{self, PopupGlass};
use crate::t;

struct ActiveRecorder {
    handle: WindowHandle<RecordBarView>,
}
impl Global for ActiveRecorder {}

pub fn is_recording(cx: &App) -> bool {
    cx.try_global::<ActiveRecorder>().is_some()
}

/// Starts H.264 MP4 recording of `region` and opens the floating HyperGlass control pill.
pub fn start(region: Rect, cx: &mut App) {
    if is_recording(cx) {
        return;
    }
    let Some(dir) = recordings_dir() else {
        log::warn!("snip record: no recordings directory available");
        return;
    };
    let stem = t!("Ekran kaydı").to_string();
    let path = next_recording_path(&dir, &stem);
    let recorder = match ScreenRecorder::start(region, path) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("snip record: failed to start: {e:#}");
            return;
        }
    };

    let screens = rf_win::dock::winmove::screens();
    let mid_x = (region.left + region.right) / 2;
    let mid_y = (region.top + region.bottom) / 2;
    let Some(screen) = screens
        .iter()
        .copied()
        .find(|s| mid_x >= s.rect.left && mid_x < s.rect.right && mid_y >= s.rect.top && mid_y < s.rect.bottom)
        .or_else(|| screens.into_iter().find(|s| s.primary))
    else {
        let _ = recorder.stop();
        return;
    };
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));

    let bar_w: f32 = 248.0;
    let bar_h: f32 = 44.0;
    let w_px = (bar_w * scale).round() as i32;
    let h_px = (bar_h * scale).round() as i32;
    let left = screen.work.left + (screen.work.width() - w_px) / 2;
    let top = screen.work.top + (16.0 * scale).round() as i32;
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);

    let dark = rf_win::accent::system_is_dark();
    let display = DisplayId::new(screen.handle as u64);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(bar_w), px(bar_h)), cx))),
        display_id: Some(display),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| cx.new(|cx| RecordBarView::new(recorder, dark, window, cx))) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveRecorder { handle });

    cx.spawn(async move |cx| {
        crate::glass::keep_out_of_capture(hwnd);
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::window::set_rounded_no_border(hwnd);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_shown(cx));
        });
    })
    .detach();
}

struct RecordBarView {
    hwnd: isize,
    recorder: Option<ScreenRecorder>,
    paused: bool,
    elapsed_ms: u64,
    stopping: bool,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _tick: Option<Task<()>>,
}

impl RecordBarView {
    fn new(recorder: ScreenRecorder, dark: bool, window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            recorder: Some(recorder),
            paused: false,
            elapsed_ms: 0,
            stopping: false,
            dark,
            popup: None,
            _watch: None,
            _tick: None,
        }
    }

    fn on_shown(&mut self, cx: &mut Context<Self>) {
        self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, 1.0));
        self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        self._tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let ok = this.update(cx, |this, cx| {
                    if let Some(ref r) = this.recorder {
                        this.elapsed_ms = r.elapsed_ms();
                        this.paused = r.is_paused();
                        crate::dock::hyperisland::push_recording(this.elapsed_ms / 1000, this.paused, cx);
                        cx.notify();
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(ref r) = self.recorder {
            self.paused = r.toggle_pause();
            cx.notify();
        }
    }

    fn stop_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.stopping {
            return;
        }
        self.stopping = true;
        let rec = self.recorder.take();
        self.popup = None;
        cx.notify();
        window.remove_window();
        cx.defer(move |cx| {
            crate::dock::hyperisland::clear_recording(cx);
            if cx.has_global::<ActiveRecorder>() {
                cx.remove_global::<ActiveRecorder>();
            }
            if let Some(r) = rec {
                cx.background_executor()
                    .spawn(async move {
                        match r.stop() {
                            Ok(path) => {
                                log::info!("snip record: saved {}", path.display());
                                // Open the folder containing the newly recorded MP4 in RustyFiles
                                if let Some(parent) = path.parent() {
                                    crate::dock::actions::run_rustyfiles(vec![parent.to_string_lossy().into_owned()]);
                                }
                            }
                            Err(e) => log::warn!("snip record: stop failed: {e:#}"),
                        }
                    })
                    .detach();
            }
            super::ended(cx);
        });
    }
}

impl Render for RecordBarView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        let fill = glass_watch::dock_panel_fill(p.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let secs = self.elapsed_ms / 1000;
        let time_str = format!("{:02}:{:02}", secs / 60, secs % 60);

        h_flex()
            .id("snip-record-bar")
            .font_family(super::ui_font(cx))
            .size_full()
            .bg(fill)
            .px_3()
            .justify_between()
            .items_center()
            .text_color(p.text)
            .child(
                h_flex()
                    .id("rec-drag")
                    .flex_1()
                    .h_full()
                    .gap_2()
                    .items_center()
                    .cursor_grab()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
                    .child(div().size(px(10.)).rounded_full().bg(if self.paused { rgb(0xFACC15) } else { rgb(0xEF4444) }))
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(if self.paused { t!("Duraklatıldı") } else { t!("KAYIT") }))
                    .child(div().text_xs().child(time_str)),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        div()
                            .id("rec-pause")
                            .size(px(28.))
                            .rounded_full()
                            .bg(hsla(0.0, 0.0, 1.0, 0.10))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .child(Icon::new(if self.paused { L::Play } else { L::Pause }).size(px(13.)))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
                    )
                    .child(
                        div()
                            .id("rec-stop")
                            .h(px(28.))
                            .px_2p5()
                            .rounded_full()
                            .bg(rgb(0xEF4444))
                            .text_color(gpui::white())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .child(Icon::new(L::Square).size(px(11.)))
                            .child(t!("Durdur"))
                            .on_click(cx.listener(|this, _, window, cx| this.stop_recording(window, cx))),
                    ),
            )
    }
}
