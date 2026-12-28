//! Native HyperGlass `Win+Space` Keyboard Layout / Input Language Switcher OSD (`rf-app`, Milestone 7).
//!
//! Zero-idle: no window, texture, or timer exists while closed. Pressing `Win+Space` in Shell mode
//! switches the foreground window's input language via `rf_win::inputlang` and shows a crisp
//! right-anchored HyperGlass OSD listing every installed language & keyboard layout (matching
//! Windows 11's `Win+Space` switcher on both Windows 10 and Windows 11 without `explorer.exe`).
//! Clicking any row switches immediately; the OSD tears itself down cleanly after 1.35 s.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex};
use rf_win::dock::panel as geo;
use rf_win::inputlang::{self, ImeTool};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

const CARD_W: f32 = 276.0;
const HEADER_H: f32 = 34.0;
const ROW_H: f32 = 52.0;
const PAD: f32 = 10.0;
const GAP: f32 = 6.0;
const AUTO_HIDE_MS: u64 = 1350;

static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug)]
pub struct KbdItem {
    pub code: String,
    pub language: String,
    pub layout_label: String,
    pub tool: ImeTool,
}

#[derive(Clone, Debug)]
pub struct KbdOsdSnapshot {
    pub items: Vec<KbdItem>,
    pub active: usize,
    pub monitor: isize,
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

/// Computes the next layout index wrapping cleanly around `len`. Pure.
pub fn next_index(current: Option<usize>, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    match current {
        Some(i) => (i + 1) % len,
        None => 0,
    }
}

/// Switches the foreground window's keyboard layout to the next installed layout and returns the
/// updated snapshot for the HyperGlass OSD. Runs on a worker thread (never on the UI thread).
pub fn cycle_and_snapshot() -> Option<KbdOsdSnapshot> {
    let fg = rf_win::window::foreground();
    let monitor = if fg != 0 {
        rf_win::switcher::monitor_handle_of_window(fg)
    } else {
        rf_win::switcher::monitor_primary().map_or(0, |m| m.handle)
    };
    let layouts = inputlang::layouts();
    let tools = inputlang::ime_tools_cached();
    let methods = inputlang::methods_of(&layouts, &tools, inputlang::layout_name);
    if methods.len() <= 1 {
        let _ = rf_win::shellhost::input_panel::next_keyboard_layout();
        return None;
    }
    let cur_layout = inputlang::of_foreground().map(|(_, l)| l).unwrap_or(0);
    let cur_idx = inputlang::active_method(&methods, cur_layout);
    let next = next_index(cur_idx, methods.len());
    if let Some(target_tool) = methods.get(next) {
        if !inputlang::activate_tool(target_tool) {
            let _ = rf_win::shellhost::input_panel::next_keyboard_layout();
        }
    }
    let items: Vec<KbdItem> = methods
        .into_iter()
        .map(|tool| {
            let hkl = if tool.layout != 0 { tool.layout } else { tool.lang as isize };
            let code = inputlang::code(hkl);
            let language = inputlang::language_name(tool.lang);
            let layout_label = tool.name.clone();
            KbdItem { code, language, layout_label, tool }
        })
        .collect();
    Some(KbdOsdSnapshot { items, active: next, monitor })
}

struct ActiveKbdOsd {
    handle: WindowHandle<KbdOsdView>,
}
impl Global for ActiveKbdOsd {}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveKbdOsd>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveKbdOsd>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Cycles to the next keyboard layout off the UI thread and displays the HyperGlass OSD if enabled.
pub fn trigger_next_layout(show_osd: bool, cx: &mut App) {
    let seq = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    cx.spawn(async move |cx| {
        let snap = cx.background_executor().spawn(async move { cycle_and_snapshot() }).await;
        if !show_osd {
            return;
        }
        if let Some(snap) = snap {
            let _ = cx.update(|cx| {
                if GENERATION.load(Ordering::Acquire) == seq {
                    show_snapshot(snap, seq, cx);
                }
            });
        }
    })
    .detach();
}

fn show_snapshot(snap: KbdOsdSnapshot, seq: u64, cx: &mut App) {
    // Reuse existing OSD window if already open for rapid Win+Space tapping
    if let Some(handle) = cx.try_global::<ActiveKbdOsd>().map(|a| a.handle) {
        if handle
            .update(cx, |v, _, cx| {
                v.snap = snap.clone();
                v.schedule_auto_hide(seq, cx);
                cx.notify();
            })
            .is_ok()
        {
            return;
        }
        cx.remove_global::<ActiveKbdOsd>();
    }

    let screens = rf_win::dock::winmove::screens();
    let Some(screen) = screens
        .iter()
        .copied()
        .find(|s| s.handle == snap.monitor)
        .or_else(|| screens.into_iter().find(|s| s.primary))
    else {
        return;
    };
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let dark = rf_win::accent::system_is_dark();

    let count = snap.items.len().min(8);
    let h_lg = PAD * 2.0 + HEADER_H + (count as f32) * ROW_H + ((count.saturating_sub(1)) as f32) * GAP;
    let w_px = (CARD_W * scale).round() as i32;
    let h_px = (h_lg * scale).round() as i32;
    let margin_r = (20.0 * scale).round() as i32;
    let margin_b = (20.0 * scale).round() as i32;
    let left = (screen.work.right - w_px - margin_r).max(screen.work.left + 8);
    let top = (screen.work.bottom - h_px - margin_b).max(screen.work.top + 8);
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);

    let display = DisplayId::new(screen.handle as u64);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(CARD_W), px(h_lg)), cx))),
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
        cx.new(|cx| KbdOsdView::new(snap, dark, seq, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveKbdOsd { handle });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::window::answer_no_activate(hwnd);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, _, cx| v.on_shown(cx));
        });
    })
    .detach();
}

struct KbdOsdView {
    hwnd: isize,
    snap: KbdOsdSnapshot,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _auto_hide: Option<Task<()>>,
}

impl KbdOsdView {
    fn new(snap: KbdOsdSnapshot, dark: bool, seq: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            hwnd: crate::look::window::hwnd_of(window),
            snap,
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

    fn pick(&mut self, idx: usize, cx: &mut Context<Self>) {
        let Some(item) = self.snap.items.get(idx).cloned() else { return };
        self.snap.active = idx;
        let seq = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        self.schedule_auto_hide(seq, cx);
        cx.background_executor()
            .spawn(async move {
                let _ = inputlang::activate_tool(&item.tool);
            })
            .detach();
        cx.notify();
    }
}

impl Render for KbdOsdView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };

        div()
            .id("kbd-layout-osd")
            .size_full()
            .rounded(px(14.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(PAD))
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(
                h_flex()
                    .h(px(HEADER_H - GAP))
                    .px_1p5()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(Icon::new(L::Languages).size(px(14.)).text_color(theme.accent))
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(t!("Klavye düzeni"))),
                    )
                    .child(div().text_xs().text_color(theme.text_secondary).child("Win + Space")),
            )
            .children(self.snap.items.iter().take(8).enumerate().map(|(i, item)| {
                let active = i == self.snap.active;
                let code = item.code.clone();
                let lang = item.language.clone();
                let layout_lbl = item.layout_label.clone();
                h_flex()
                    .id(("kbd-osd-row", i))
                    .h(px(ROW_H))
                    .px_2p5()
                    .gap_2p5()
                    .rounded(px(9.))
                    .border_1()
                    .items_center()
                    .cursor_pointer()
                    .when(active, |d| d.bg(with_alpha(theme.accent, 0.24)).border_color(theme.accent))
                    .when(!active, |d| d.bg(wash).border_color(transparent_black()).hover(|s| s.border_color(border)))
                    .child(
                        div()
                            .w(px(38.))
                            .h(px(30.))
                            .rounded(px(7.))
                            .bg(if active { theme.accent } else { with_alpha(theme.text, 0.10) })
                            .text_color(if active { gpui::white() } else { theme.text })
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(code),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(lang))
                            .child(div().text_xs().text_color(theme.text_secondary).truncate().child(layout_lbl)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(i, cx)))
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::next_index;

    #[test]
    fn next_index_cycles_cleanly() {
        assert_eq!(next_index(None, 3), 0);
        assert_eq!(next_index(Some(0), 3), 1);
        assert_eq!(next_index(Some(2), 3), 0);
        assert_eq!(next_index(Some(0), 0), 0);
    }
}
