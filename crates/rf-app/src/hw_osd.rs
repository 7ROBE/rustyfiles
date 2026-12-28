//! Zero-idle HyperGlass Hardware OSD Pill for Volume, Brightness, and Media keys (`rf-app`, Milestone 8).
//!
//! Anchored bottom-center above the Dock by default (matching Windows 11's sleek flyout pill,
//! rendered in live HyperGlass) or top-center when selected in Settings (`shell_hw_osd_mode`).
//! No GPUI window exists while closed; rapid key presses reuse the open capsule and reset its
//! 1.55 s auto-teardown timer. Click-through (`WS_EX_NOACTIVATE`) so it never steals focus from
//! games or apps.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::*;
use rf_settings::HwOsdMode;
use rf_ui::{Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::Rect;
use rf_win::dock::panel as geo;

use crate::glass_watch::{self, PopupGlass};
use crate::theme::Palette as ThemePalette;

const PILL_W: f32 = 256.0;
const MEDIA_W: f32 = 286.0;
const PILL_H: f32 = 52.0;
const AUTO_HIDE_MS: u64 = 1550;

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// What the Hardware OSD pill is currently displaying.
#[derive(Clone, Debug, PartialEq)]
pub enum OsdKind {
    Volume { percent: u8, muted: bool },
    Brightness { percent: u8 },
    Media { title: String, artist: String, playing: bool },
}

/// Computes the screen-space device-pixel rectangle for the OSD pill on `work`. Pure.
pub fn osd_rect(work: Rect, scale: f32, width_lg: f32, height_lg: f32, top: bool) -> Rect {
    let w = (width_lg * scale).round() as i32;
    let h = (height_lg * scale).round() as i32;
    let cx = work.left + (work.width() - w) / 2;
    let margin = (20.0 * scale).round() as i32;
    let y = if top {
        work.top + margin
    } else {
        (work.bottom - h - margin).max(work.top + 8)
    };
    Rect::new(cx, y, cx + w, y + h)
}

/// Whether the dedicated Hardware OSD pill should show under `mode`. Pure.
pub fn pill_enabled(mode: HwOsdMode) -> bool {
    matches!(mode, HwOsdMode::BottomPill | HwOsdMode::TopPill)
}

struct ActiveHwOsd {
    handle: WindowHandle<HwOsdView>,
    hwnd: isize,
    top: bool,
    wide: bool,
}
impl Global for ActiveHwOsd {}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveHwOsd>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveHwOsd>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Shows or updates the HyperGlass Hardware OSD pill if enabled in Settings.
pub fn show(kind: OsdKind, cx: &mut App) {
    let mode = cx
        .try_global::<crate::settings::Settings>()
        .map_or(HwOsdMode::BottomPill, |s| s.shell_hw_osd_mode);
    if !pill_enabled(mode) {
        return;
    }
    let top = mode == HwOsdMode::TopPill;
    let wide = matches!(kind, OsdKind::Media { .. });
    let seq = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;

    if let Some((handle, prev_top, prev_wide)) = cx.try_global::<ActiveHwOsd>().map(|a| (a.handle, a.top, a.wide)) {
        if prev_top == top && prev_wide == wide {
            if handle
                .update(cx, |v, _, cx| {
                    v.kind = kind.clone();
                    v.schedule_auto_hide(seq, cx);
                    cx.notify();
                })
                .is_ok()
            {
                return;
            }
        }
        close(cx);
    }

    let screens = rf_win::dock::winmove::screens();
    let fg = rf_win::window::foreground();
    let target_mon = if fg != 0 {
        rf_win::switcher::monitor_handle_of_window(fg)
    } else {
        0
    };
    let Some(screen) = screens
        .iter()
        .copied()
        .find(|s| s.handle == target_mon)
        .or_else(|| screens.into_iter().find(|s| s.primary))
    else {
        return;
    };
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let dark = rf_win::accent::system_is_dark();

    let w_lg = if wide { MEDIA_W } else { PILL_W };
    let rect = osd_rect(screen.work, scale, w_lg, PILL_H, top);
    let display = DisplayId::new(screen.handle as u64);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(w_lg), px(PILL_H)), cx))),
        display_id: Some(display),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| HwOsdView::new(kind, dark, seq, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveHwOsd { handle, hwnd, top, wide });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::window::answer_no_activate(hwnd);
        rf_win::window::set_click_through(hwnd);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, rect);
        geo::show_at(hwnd, rect);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_shown(cx));
        });
    })
    .detach();
}

/// Convenience helper: reads current master volume off the UI thread and displays the Volume OSD.
pub fn show_current_volume(cx: &mut App) {
    let mode = cx
        .try_global::<crate::settings::Settings>()
        .map_or(HwOsdMode::BottomPill, |s| s.shell_hw_osd_mode);
    if !pill_enabled(mode) {
        return;
    }
    cx.spawn(async move |cx| {
        let snap = cx.background_executor().spawn(async { rf_win::sysstatus::audio::read_once() }).await;
        if snap.available {
            let pct = (snap.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
            let _ = cx.update(|cx| show(OsdKind::Volume { percent: pct, muted: snap.muted }, cx));
        }
    })
    .detach();
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

struct HwOsdView {
    hwnd: isize,
    kind: OsdKind,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _auto_hide: Option<Task<()>>,
}

impl HwOsdView {
    fn new(kind: OsdKind, dark: bool, seq: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            hwnd: crate::look::window::hwnd_of(window),
            kind,
            dark,
            popup: None,
            _watch: None,
            _auto_hide: None,
        };
        this.schedule_auto_hide(seq, cx);
        this
    }

    fn on_shown(&mut self, cx: &mut Context<Self>) {
        self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, 1.0));
        self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        cx.notify();
    }

    fn schedule_auto_hide(&mut self, seq: u64, cx: &mut Context<Self>) {
        self._auto_hide = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(Duration::from_millis(AUTO_HIDE_MS)).await;
            if GENERATION.load(Ordering::Acquire) == seq {
                let _ = cx.update(close);
            }
        }));
    }
}

impl Render for HwOsdView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.16) } else { with_alpha(gpui::black(), 0.14) };
        let track = if self.dark { with_alpha(gpui::white(), 0.16) } else { with_alpha(gpui::black(), 0.14) };

        let content: AnyElement = match &self.kind {
            OsdKind::Volume { percent, muted } => {
                let icon = if *muted || *percent == 0 {
                    L::VolumeX
                } else if *percent < 50 {
                    L::Volume1
                } else {
                    L::Volume2
                };
                let bar_w = if *muted { 0.0 } else { (*percent as f32 / 100.0).clamp(0.0, 1.0) };
                let bar_col = if *muted { theme.text_secondary } else { theme.accent };
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_3()
                    .child(Icon::new(icon).size(px(18.)).text_color(if *muted { theme.text_secondary } else { theme.text }))
                    .child(
                        div()
                            .flex_1()
                            .h(px(5.))
                            .rounded_full()
                            .bg(track)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(bar_w)).rounded_full().bg(bar_col)),
                    )
                    .child(
                        div()
                            .w(px(30.))
                            .text_right()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if *muted { theme.text_secondary } else { theme.text })
                            .child(format!("{percent}")),
                    )
                    .into_any_element()
            }
            OsdKind::Brightness { percent } => {
                let bar_w = (*percent as f32 / 100.0).clamp(0.0, 1.0);
                let warm: Hsla = rgb(0xF59E0B).into();
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_3()
                    .child(Icon::new(L::Sun).size(px(18.)).text_color(warm))
                    .child(
                        div()
                            .flex_1()
                            .h(px(5.))
                            .rounded_full()
                            .bg(track)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(bar_w)).rounded_full().bg(warm)),
                    )
                    .child(
                        div()
                            .w(px(30.))
                            .text_right()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{percent}")),
                    )
                    .into_any_element()
            }
            OsdKind::Media { title, artist, playing } => {
                let icon = if *playing { L::Play } else { L::Pause };
                h_flex()
                    .w_full()
                    .items_center()
                    .gap_2p5()
                    .child(
                        div()
                            .size(px(28.))
                            .rounded_full()
                            .bg(with_alpha(theme.accent, 0.22))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(Icon::new(icon).size(px(13.)).text_color(theme.accent)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(title.clone()))
                            .child(div().text_xs().text_color(theme.text_secondary).truncate().child(artist.clone())),
                    )
                    .into_any_element()
            }
        };

        h_flex()
            .id("hyperglass-hw-osd")
            .size_full()
            .px_4()
            .rounded(px(26.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .items_center()
            .child(content)
    }
}

/// Lightweight background watcher inside the Dock process that drives the Hardware OSD pill
/// whenever `shell_hw_osd_mode` is `BottomPill` or `TopPill` — even when HyperIsland is off.
pub struct OsdWatcher {
    _audio: rf_win::sysstatus::Subscription,
    _watch: rf_win::sysstatus::Subscription,
    _media: rf_win::sysstatus::media::Media,
    _pump: Task<()>,
}
impl Global for OsdWatcher {}

pub fn on_settings(cx: &mut App) {
    let want = cx
        .try_global::<crate::settings::Settings>()
        .is_some_and(|s| pill_enabled(s.shell_hw_osd_mode) && !s.desktop_only);
    match (want, cx.has_global::<OsdWatcher>()) {
        (true, false) => start_watcher(cx),
        (false, true) => {
            cx.remove_global::<OsdWatcher>();
            close(cx);
        }
        _ => {}
    }
}

fn start_watcher(cx: &mut App) {
    use futures::StreamExt as _;
    use futures::channel::mpsc::unbounded;
    use rf_win::shellhost::appcmd::{Shell, shell_now};
    use rf_win::sysstatus::{audio, hyperwatch, media};
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    let (tx, mut rx) = unbounded::<OsdKind>();
    let last_key = Arc::new(Mutex::new(None::<Instant>));

    let k_watch = last_key.clone();
    let tx_bright = tx.clone();
    let last_bright = Mutex::new(None::<u32>);
    let watch = hyperwatch::start(move |sig| match sig {
        hyperwatch::Signal::UserKey => {
            *k_watch.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
        }
        hyperwatch::Signal::PanelBrightness(v) => {
            let mut prev = last_bright.lock().unwrap_or_else(|e| e.into_inner());
            if prev.is_some_and(|p| p != v) && shell_now() == Shell::Nobody {
                let _ = tx_bright.unbounded_send(OsdKind::Brightness { percent: v.min(100) as u8 });
            }
            *prev = Some(v);
        }
        hyperwatch::Signal::LockKey(_) => {}
    });

    let k_audio = last_key.clone();
    let tx_audio = tx.clone();
    let last_vol = Mutex::new(None::<(u8, bool)>);
    let audio_sub = audio::subscribe(move |snap| {
        if !snap.available {
            return;
        }
        let pct = (snap.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
        let cur = (pct, snap.muted);
        let mut prev = last_vol.lock().unwrap_or_else(|e| e.into_inner());
        let changed = prev.is_some_and(|p| p != cur);
        *prev = Some(cur);
        if !changed {
            return;
        }
        let recent_key = k_audio
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| t.elapsed() <= Duration::from_millis(650));
        if recent_key && (shell_now() == Shell::Nobody || crate::shell::keylayer::volume_keys_ours()) {
            let _ = tx_audio.unbounded_send(OsdKind::Volume { percent: pct, muted: snap.muted });
        }
    });

    let k_media = last_key.clone();
    let tx_media = tx.clone();
    let last_media = Mutex::new(None::<(String, String, bool)>);
    let media_watch = media::subscribe(move |snap| {
        let Some(s) = snap.session.as_ref() else { return };
        if s.title.is_empty() {
            return;
        }
        let cur = (s.title.clone(), s.artist.clone(), s.playing);
        let mut prev = last_media.lock().unwrap_or_else(|e| e.into_inner());
        let recent_key = k_media
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|t| t.elapsed() <= Duration::from_millis(750));
        let notify = prev.as_ref().is_some_and(|p| (p.0 != cur.0 || p.1 != cur.1 || p.2 != cur.2) && recent_key);
        *prev = Some(cur);
        if notify && shell_now() == Shell::Nobody {
            let _ = tx_media.unbounded_send(OsdKind::Media {
                title: s.title.clone(),
                artist: s.artist.clone(),
                playing: s.playing,
            });
        }
    });

    let pump = cx.spawn(async move |cx| {
        while let Some(kind) = rx.next().await {
            let _ = cx.update(|cx| show(kind, cx));
        }
    });

    cx.set_global(OsdWatcher {
        _audio: audio_sub,
        _watch: watch,
        _media: media_watch,
        _pump: pump,
    });
}

#[cfg(test)]
mod tests {
    use super::{HwOsdMode, Rect, osd_rect, pill_enabled};

    #[test]
    fn osd_rect_centers_horizontally_for_bottom_and_top() {
        let work = Rect::new(0, 0, 1920, 1020);
        let bottom = osd_rect(work, 1.0, 256.0, 52.0, false);
        assert_eq!(bottom.left, (1920 - 256) / 2);
        assert_eq!(bottom.bottom, 1000);
        let top = osd_rect(work, 1.0, 256.0, 52.0, true);
        assert_eq!(top.left, (1920 - 256) / 2);
        assert_eq!(top.top, 20);
        assert!(pill_enabled(HwOsdMode::BottomPill));
        assert!(pill_enabled(HwOsdMode::TopPill));
        assert!(!pill_enabled(HwOsdMode::HyperIslandOnly));
        assert!(!pill_enabled(HwOsdMode::WindowsDefault));
    }
}
