//! Always-Arabic Prayer Times & Adhkar (`أوقات الصلاة والأذكار`) HyperGlass Dock flyout,
//! modeled on Awqat Salaat with integrated interactive Adhkar (أذكار) tasbih counters and
//! live Dock placement controls.

use std::time::{Duration, Instant};

use gpui::*;
use rf_core::prayer::{
    self, DhikrCategory, PrayerMethod, PrayerRowState, VERSE_LINE_1, VERSE_LINE_2,
};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::panel::{self as geo, CloseCause};

use super::panel_parts::Look;
use super::prayer_state;
use crate::glass_watch::{self, PopupGlass};
use crate::settings::{DockWidgetPlace, Settings};

pub const WIDTH: f32 = 316.0;
pub const HEIGHT_TIMES: f32 = 514.0;
const HEIGHT_ADHKAR: f32 = 536.0;
const HEIGHT_SETTINGS: f32 = 532.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Times,
    Adhkar,
    Settings,
}

pub struct PrayerView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    focus: FocusHandle,
    _tick: Option<Task<()>>,
    tab: Tab,
    adhkar_cat: DhikrCategory,
    city_input: String,
    city_focused: bool,
    city_search_results: Vec<rf_win::weather::GeoPlace>,
    city_searching: bool,
    city_search_gen: u64,
}

impl PrayerView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            focus: cx.focus_handle(),
            _tick: None,
            tab: Tab::Times,
            adhkar_cat: prayer_state::suggested_adhkar_category(),
            city_input: String::new(),
            city_focused: false,
            city_search_results: Vec::new(),
            city_searching: false,
            city_search_gen: 0,
        }
    }

    pub fn desired_size(&self) -> (f32, f32) {
        let h = match self.tab {
            Tab::Times => HEIGHT_TIMES,
            Tab::Adhkar => HEIGHT_ADHKAR,
            Tab::Settings => HEIGHT_SETTINGS,
        };
        (WIDTH, h)
    }

    pub fn on_open(&mut self, _dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.adhkar_cat = prayer_state::suggested_adhkar_category();
        self.city_focused = false;
        cx.defer(prayer_state::recompute_now);
        self.start_ticker(cx);
        cx.notify();
    }

    pub fn on_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = None;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub fn on_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        self.anim = Some((Instant::now(), false));
        cx.notify();
    }

    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self._tick = None;
        self.city_focused = false;
        cx.notify();
    }

    /// Ticks every second while the flyout is open so the live Arabic countdown moves smoothly.
    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        self._tick = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |me, cx| {
                    if !me.shown {
                        return false;
                    }
                    cx.defer(prayer_state::recompute_now);
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.city_focused = false;
        let sz = self.desired_size();
        cx.defer(move |cx| super::panel::relayout_sized(super::panel::PRAYER, sz, cx));
        cx.notify();
    }

    fn trigger_city_search(&mut self, cx: &mut Context<Self>) {
        let q = self.city_input.trim().to_string();
        self.city_search_gen = self.city_search_gen.wrapping_add(1);
        let seq = self.city_search_gen;
        if q.chars().count() < 2 {
            self.city_search_results.clear();
            self.city_searching = false;
            cx.notify();
            return;
        }
        self.city_searching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move {
                    // Try Arabic results first for authentic Arabic city & country names.
                    match rf_win::weather::search_cities(&q, 5, "ar") {
                        Ok(list) if !list.is_empty() => list,
                        _ => rf_win::weather::search_cities(&q, 5, "en").unwrap_or_default(),
                    }
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                if me.city_search_gen == seq {
                    me.city_searching = false;
                    me.city_search_results = results;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn choose_city(&mut self, city: String, cx: &mut Context<Self>) {
        self.city_input.clear();
        self.city_search_results.clear();
        self.city_focused = false;
        cx.defer(move |cx| {
            crate::settings::update(cx, |s| s.dock_prayer_city = city);
            prayer_state::start_or_reload(cx);
        });
        cx.notify();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            if self.city_focused {
                self.city_focused = false;
                cx.notify();
            } else if self.tab != Tab::Times {
                self.set_tab(Tab::Times, cx);
            } else {
                cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
            }
            return;
        }
        if self.tab == Tab::Settings && self.city_focused {
            if key == "backspace" {
                cx.stop_propagation();
                self.city_input.pop();
                self.trigger_city_search(cx);
            } else if key == "enter" {
                cx.stop_propagation();
                if let Some(first) = self.city_search_results.first().cloned() {
                    self.choose_city(first.name, cx);
                } else if !self.city_input.trim().is_empty() {
                    let q = self.city_input.trim().to_string();
                    self.choose_city(q, cx);
                }
            } else if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                if let Some(ch) = ev.keystroke.key_char.as_deref() {
                    if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                        cx.stop_propagation();
                        self.city_input.push_str(ch);
                        self.trigger_city_search(cx);
                    }
                }
            }
        }
    }

    fn render_header(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gold: Hsla = look.accent;
        let gold_bg: Hsla = look.accent.opacity(if look.dark { 0.16 } else { 0.14 });
        let hover = look.pal.hover_fill().hsla();
        let pressed = look.pal.pressed_fill().hsla();
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();

        let title = match self.tab {
            Tab::Times => "أوقات الصلاة",
            Tab::Adhkar => "الأذكار اليومية",
            Tab::Settings => "إعدادات الصلاة",
        };
        let is_adhkar = self.tab == Tab::Adhkar;
        let is_settings = self.tab == Tab::Settings;

        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            // Left: Action icons (matching Awqat Salaat's top-right toolbar, mirrored naturally for Arabic RTL)
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .id("prayer-btn-settings")
                            .size(px(28.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(is_settings, |d| d.bg(gold_bg))
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(pressed))
                            .child(Icon::new(L::Settings).size(px(14.)).text_color(if is_settings { gold } else { muted }))
                            .on_click(cx.listener(|me, _, _, cx| {
                                me.set_tab(if me.tab == Tab::Settings { Tab::Times } else { Tab::Settings }, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("prayer-btn-refresh")
                            .size(px(28.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(pressed))
                            .child(Icon::new(L::RefreshCw).size(px(13.5)).text_color(muted))
                            .on_click(cx.listener(|_, _, _, cx| {
                                prayer_state::start_or_reload(cx);
                            })),
                    )
                    .child(
                        div()
                            .id("prayer-btn-adhkar")
                            .h(px(26.))
                            .px(px(9.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .border_1()
                            .border_color(if is_adhkar { gold.opacity(0.55) } else { look.pal.separator().hsla().opacity(0.6) })
                            .bg(if is_adhkar { gold_bg } else { look.pal.field_fill().hsla() })
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(pressed))
                            .child(Icon::new(L::Sparkles).size(px(12.)).text_color(if is_adhkar { gold } else { gold.opacity(0.85) }))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_adhkar { gold } else { text })
                                    .child(if is_adhkar { "المواقيت" } else { "الأذكار" }),
                            )
                            .on_click(cx.listener(|me, _, _, cx| {
                                me.set_tab(if me.tab == Tab::Adhkar { Tab::Times } else { Tab::Adhkar }, cx);
                            })),
                    ),
            )
            // Right: Title + Golden Crescent emblem
            .child(
                h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text)
                            .child(title),
                    )
                    .child(Icon::new(L::Moon).size(px(15.)).text_color(gold)),
            )
            .into_any_element()
    }

    fn render_times_tab(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gold: Hsla = look.accent;
        let gold_soft_bg: Hsla = look.accent.opacity(if look.dark { 0.15 } else { 0.13 });
        let gold_border: Hsla = look.accent.opacity(if look.dark { 0.42 } else { 0.36 });
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let passed_col = muted.opacity(0.68);
        let sep = look.pal.separator().hsla();

        let Some(live) = prayer_state::live(cx) else {
            return div().flex_1().flex().items_center().justify_center().text_color(muted).child("جارٍ حساب المواقيت…").into_any_element();
        };
        let place = prayer_state::place_label(cx);

        let mut rows_col = v_flex().w_full().gap(px(3.));
        for row in &live.rows {
            let (row_color, icon_name, is_next) = match row.state {
                PrayerRowState::Passed => (passed_col, L::Check, false),
                PrayerRowState::Next => (gold, L::ArrowLeft, true),
                PrayerRowState::Upcoming => (text, L::Clock, false),
            };
            rows_col = rows_col.child(
                h_flex()
                    .w_full()
                    .h(px(33.))
                    .px(px(10.))
                    .rounded(px(9.))
                    .items_center()
                    .justify_between()
                    .when(is_next, |d| {
                        d.bg(gold_soft_bg)
                            .border_1()
                            .border_color(gold_border)
                    })
                    // Left: Formatted time (e.g., 15:20)
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(if is_next { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(row_color)
                            .child(row.time_text.clone()),
                    )
                    // Right: Arabic prayer name + status icon (Check / Bent Arrow / Clock)
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(9.))
                            .child(
                                div()
                                    .text_size(px(14.))
                                    .font_weight(if is_next { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                    .text_color(row_color)
                                    .child(row.name_ar),
                            )
                            .child(
                                Icon::new(icon_name)
                                    .size(px(13.5))
                                    .text_color(if is_next { gold } else { row_color.opacity(0.85) }),
                            ),
                    ),
            );
        }

        let countdown_text = if live.next_is_tomorrow {
            format!("الفجر غداً بعد {}", live.countdown_hms())
        } else {
            format!("المتبقي لـ {} · {}", live.next_name_ar, live.countdown_hms())
        };

        v_flex()
            .w_full()
            .flex_1()
            .gap(px(10.))
            // Centered Arabic Date & Location Hero (Image 1 aesthetic)
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(px(3.))
                    .pt(px(2.))
                    .child(div().text_size(px(13.5)).text_color(muted).child(live.weekday_ar))
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(text.opacity(0.92))
                            .child(format!("{} هـ", live.hijri_text_ar)),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(muted)
                            .child(place),
                    )
                    .child(
                        div()
                            .mt(px(4.))
                            .px(px(12.))
                            .py(px(3.5))
                            .rounded_full()
                            .bg(gold_soft_bg)
                            .border_1()
                            .border_color(gold_border)
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gold)
                            .child(countdown_text),
                    ),
            )
            // 6 Prayer Time Rows
            .child(rows_col)
            // Ornamental Calligraphic Quranic Verse Footer (matching Image 1, zero BiDi bracket reversal)
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(px(2.))
                    .pt(px(2.))
                    .pb(px(4.))
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .gap_2()
                            .mb(px(3.))
                            .child(div().flex_1().h(px(1.)).bg(sep.opacity(0.6)))
                            .child(div().text_size(px(9.)).text_color(gold.opacity(0.8)).child("✦"))
                            .child(div().flex_1().h(px(1.)).bg(sep.opacity(0.6))),
                    )
                    .child(
                        div()
                            .text_size(px(15.5))
                            .line_height(px(24.))
                            .font_family("Traditional Arabic")
                            .text_color(text.opacity(0.82))
                            .text_center()
                            .child(VERSE_LINE_1),
                    )
                    .child(
                        div()
                            .text_size(px(15.5))
                            .line_height(px(24.))
                            .font_family("Traditional Arabic")
                            .text_color(text.opacity(0.82))
                            .text_center()
                            .child(VERSE_LINE_2),
                    ),
            )
            .into_any_element()
    }

    fn render_adhkar_tab(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gold: Hsla = look.accent;
        let done_green: Hsla = if look.dark { rgb(0x4ADE80).into() } else { rgb(0x15803D).into() };
        let gold_bg: Hsla = look.accent.opacity(if look.dark { 0.16 } else { 0.14 });
        let done_bg: Hsla = done_green.opacity(if look.dark { 0.14 } else { 0.11 });
        let card_bg = look.pal.field_fill().hsla();
        let hover = look.pal.hover_fill().hsla();
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let sep = look.pal.separator().hsla();

        let items = prayer::adhkar_for(self.adhkar_cat);
        let completed_count = items
            .iter()
            .filter(|it| prayer_state::dhikr_count(it.id, cx) >= it.count)
            .count();

        // Category pills in RTL visual order (Morning on the right -> Sleep on the left)
        let mut cat_row = h_flex().w_full().gap(px(5.)).justify_between();
        for cat in DhikrCategory::ALL.into_iter().rev() {
            let active = cat == self.adhkar_cat;
            cat_row = cat_row.child(
                div()
                    .id(("adhkar-cat", cat as usize))
                    .flex_1()
                    .h(px(28.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                    .bg(if active { gold_bg } else { card_bg })
                    .hover(move |s| s.bg(hover))
                    .text_size(px(11.5))
                    .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                    .text_color(if active { gold } else { text })
                    .child(cat.arabic_title())
                    .on_click(cx.listener(move |me, _, _, cx| {
                        me.adhkar_cat = cat;
                        cx.notify();
                    })),
            );
        }

        let current_cat = self.adhkar_cat;
        let mut list = v_flex().w_full().gap(px(8.));
        for (i, item) in items.iter().enumerate() {
            let cur = prayer_state::dhikr_count(item.id, cx);
            let done = cur >= item.count;
            let frac = (f32::from(cur) / f32::from(item.count.max(1))).clamp(0.0, 1.0);
            let id_key = item.id;
            let max_cnt = item.count;
            list = list.child(
                div()
                    .id(("dhikr-card", i))
                    .w_full()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(if done { done_green.opacity(0.45) } else { sep.opacity(0.45) })
                    .bg(if done { done_bg } else { card_bg })
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        prayer_state::tap_dhikr(id_key, max_cnt, cx);
                    }))
                    .child(
                        v_flex()
                            .w_full()
                            .px(px(11.))
                            .py(px(9.))
                            .gap(px(6.))
                            .child(
                                div()
                                    .w_full()
                                    .text_right()
                                    .text_size(px(13.5))
                                    .line_height(px(22.))
                                    .text_color(if done { text.opacity(0.75) } else { text })
                                    .child(item.text),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    // Counter badge on left
                                    .child(
                                        h_flex()
                                            .px(px(8.))
                                            .py(px(2.))
                                            .rounded_full()
                                            .gap_1()
                                            .items_center()
                                            .bg(if done { done_green.opacity(0.22) } else { gold_bg })
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(if done { done_green } else { gold })
                                            .when(done, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(done_green)))
                                            .child(if done { "مكتمل".to_string() } else { format!("{cur} / {max_cnt}") }),
                                    )
                                    // Note on right
                                    .child(
                                        div()
                                            .flex_1()
                                            .text_right()
                                            .text_size(px(10.5))
                                            .text_color(muted)
                                            .child(item.note),
                                    ),
                            ),
                    )
                    // Subtle bottom tasbih progress strip
                    .child(
                        div()
                            .w_full()
                            .h(px(2.5))
                            .bg(sep.opacity(0.25))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .bg(if done { done_green } else { gold }),
                            ),
                    ),
            );
        }

        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .child(cat_row)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .id("adhkar-reset")
                            .px(px(8.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .bg(card_bg)
                            .hover(move |s| s.bg(hover))
                            .text_size(px(11.))
                            .text_color(muted)
                            .child("إعادة العداد")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                prayer_state::reset_category(current_cat, cx);
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(muted)
                            .child(format!("{} · {completed_count} / {}", current_cat.arabic_full_title(), items.len())),
                    ),
            )
            .child(
                div()
                    .id("prayer-adhkar-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(2.))
                    .child(list),
            )
            .into_any_element()
    }

    fn render_settings_tab(&self, look: &Look, cx: &mut Context<Self>) -> AnyElement {
        let gold: Hsla = look.accent;
        let gold_bg: Hsla = look.accent.opacity(if look.dark { 0.16 } else { 0.14 });
        let card_bg = look.pal.field_fill().hsla();
        let hover = look.pal.hover_fill().hsla();
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let sep = look.pal.separator().hsla();

        let s = cx.global::<Settings>().clone();

        // 1. Dock Placement buttons
        let places = [
            (DockWidgetPlace::LeftStart, "أقصى اليسار"),
            (DockWidgetPlace::Left, "اليسار"),
            (DockWidgetPlace::Right, "اليمين (قبل الأيقونات)"),
            (DockWidgetPlace::RightEnd, "اليمين (بجانب الساعة)"),
            (DockWidgetPlace::Hidden, "إخفاء"),
        ];
        let mut place_wrap = div().w_full().flex().flex_wrap().justify_end().gap(px(5.));
        for (idx, (pl, lbl)) in places.into_iter().enumerate() {
            let active = s.dock_prayer_place == pl;
            place_wrap = place_wrap.child(
                div()
                    .id(("prayer-place", idx))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                    .bg(if active { gold_bg } else { card_bg })
                    .hover(move |st| st.bg(hover))
                    .text_size(px(11.))
                    .text_color(if active { gold } else { text })
                    .child(lbl)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.defer(move |cx| {
                            crate::settings::update(cx, |st| st.dock_prayer_place = pl);
                            super::host::refresh_widget_places(cx);
                        });
                        cx.notify();
                    })),
            );
        }

        // 2. City search + quick Arabic city pills
        let mut city_chips = div().w_full().flex().flex_wrap().justify_end().gap(px(5.));
        let is_auto = s.dock_prayer_city.trim().is_empty();
        city_chips = city_chips.child(
            div()
                .id("prayer-city-auto")
                .px(px(8.))
                .py(px(3.5))
                .rounded(px(7.))
                .cursor_pointer()
                .border_1()
                .border_color(if is_auto { gold.opacity(0.6) } else { sep.opacity(0.45) })
                .bg(if is_auto { gold_bg } else { card_bg })
                .hover(move |st| st.bg(hover))
                .text_size(px(11.))
                .text_color(if is_auto { gold } else { text })
                .child("تلقائي")
                .on_click(cx.listener(|me, _, _, cx| me.choose_city(String::new(), cx))),
        );
        for (idx, &(ar, en)) in prayer_state::QUICK_CITIES.iter().enumerate() {
            let active = s.dock_prayer_city.eq_ignore_ascii_case(en) || s.dock_prayer_city.trim() == ar;
            city_chips = city_chips.child(
                div()
                    .id(("prayer-qcity", idx))
                    .px(px(8.))
                    .py(px(3.5))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                    .bg(if active { gold_bg } else { card_bg })
                    .hover(move |st| st.bg(hover))
                    .text_size(px(11.))
                    .text_color(if active { gold } else { text })
                    .child(ar)
                    .on_click(cx.listener(move |me, _, _, cx| me.choose_city(en.to_string(), cx))),
            );
        }

        // 3. Calculation method selector
        let mut method_wrap = div().w_full().flex().flex_wrap().justify_end().gap(px(4.));
        for (idx, m) in PrayerMethod::ALL.into_iter().enumerate() {
            let active = s.dock_prayer_method == m;
            method_wrap = method_wrap.child(
                div()
                    .id(("prayer-method", idx))
                    .px(px(7.))
                    .py(px(3.5))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                    .bg(if active { gold_bg } else { card_bg })
                    .hover(move |st| st.bg(hover))
                    .text_size(px(10.5))
                    .text_color(if active { gold } else { text })
                    .child(m.arabic_name())
                    .on_click(cx.listener(move |_, _, _, cx| {
                        prayer_state::set_method(m, cx);
                        cx.notify();
                    })),
            );
        }

        // 4. Hijri offset (-2..=+2)
        let mut hijri_row = h_flex().w_full().gap(px(5.)).justify_end();
        for off in [-2i8, -1, 0, 1, 2] {
            let active = s.dock_prayer_hijri_offset == off;
            let lbl = if off > 0 { format!("+{off}") } else { off.to_string() };
            hijri_row = hijri_row.child(
                div()
                    .id(("prayer-hijri", (off + 2) as usize))
                    .w(px(36.))
                    .h(px(26.))
                    .rounded(px(7.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                    .bg(if active { gold_bg } else { card_bg })
                    .hover(move |st| st.bg(hover))
                    .text_size(px(11.5))
                    .text_color(if active { gold } else { text })
                    .child(lbl)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        crate::settings::update(cx, |st| st.dock_prayer_hijri_offset = off);
                        cx.defer(prayer_state::recompute_now);
                        cx.notify();
                    })),
            );
        }

        let toggle_chip = |id: &'static str, label: &'static str, active: bool, on_tap: Box<dyn Fn(&mut App)>| {
            div()
                .id(id)
                .px(px(10.))
                .py(px(5.))
                .rounded(px(8.))
                .cursor_pointer()
                .border_1()
                .border_color(if active { gold.opacity(0.6) } else { sep.opacity(0.45) })
                .bg(if active { gold_bg } else { card_bg })
                .hover(move |st| st.bg(hover))
                .text_size(px(11.5))
                .text_color(if active { gold } else { text })
                .child(label)
                .on_click(move |_, _, cx| on_tap(cx))
        };

        let search_box = div()
            .id("prayer-city-input")
            .w_full()
            .h(px(30.))
            .px(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(if self.city_focused { gold } else { sep.opacity(0.6) })
            .bg(card_bg)
            .flex()
            .items_center()
            .justify_between()
            .cursor_text()
            .on_click(cx.listener(|me, _, window, cx| {
                me.city_focused = true;
                window.focus(&me.focus, cx);
                cx.notify();
            }))
            .child(Icon::new(L::Search).size(px(13.)).text_color(muted))
            .child(
                div()
                    .flex_1()
                    .text_right()
                    .text_size(px(12.))
                    .text_color(if self.city_input.is_empty() { muted } else { text })
                    .child(if self.city_input.is_empty() {
                        "ابحث عن مدينة أخرى…".to_string()
                    } else {
                        format!("{}{}", self.city_input, if self.city_focused { "|" } else { "" })
                    }),
            );

        let search_results = (!self.city_search_results.is_empty()).then(|| {
            let mut list = v_flex().w_full().gap(px(3.)).mt(px(4.));
            for (i, place) in self.city_search_results.iter().enumerate() {
                let p_name = place.name.clone();
                let label = place.display_dash();
                list = list.child(
                    div()
                        .id(("prayer-sr", i))
                        .w_full()
                        .px(px(9.))
                        .py(px(5.))
                        .rounded(px(7.))
                        .bg(card_bg)
                        .hover(move |st| st.bg(hover))
                        .cursor_pointer()
                        .text_right()
                        .text_size(px(11.5))
                        .text_color(text)
                        .child(label)
                        .on_click(cx.listener(move |me, _, _, cx| me.choose_city(p_name.clone(), cx))),
                );
            }
            list
        });

        div()
            .id("prayer-settings-scroll")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(
                v_flex()
                    .w_full()
                    .gap(px(10.))
                    // Placement
                    .child(
                        v_flex()
                            .w_full()
                            .items_end()
                            .gap(px(5.))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child("المكان في شريط Dock"))
                            .child(place_wrap),
                    )
                    // City
                    .child(
                        v_flex()
                            .w_full()
                            .items_end()
                            .gap(px(5.))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child("المدينة"))
                            .child(search_box)
                            .children(search_results)
                            .child(city_chips),
                    )
                    // Calculation method
                    .child(
                        v_flex()
                            .w_full()
                            .items_end()
                            .gap(px(5.))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child("طريقة الحساب"))
                            .child(method_wrap),
                    )
                    // Toggles (Asr, 12h, Alerts)
                    .child(
                        h_flex()
                            .w_full()
                            .flex_wrap()
                            .justify_end()
                            .gap(px(5.))
                            .child(toggle_chip(
                                "prayer-asr",
                                if s.dock_prayer_asr_hanafi { "العصر: حنفي" } else { "العصر: الجمهور" },
                                s.dock_prayer_asr_hanafi,
                                Box::new(|cx| {
                                    cx.defer(|cx| {
                                        crate::settings::update(cx, |st| st.dock_prayer_asr_hanafi = !st.dock_prayer_asr_hanafi);
                                        prayer_state::recompute_now(cx);
                                    });
                                }),
                            ))
                            .child(toggle_chip(
                                "prayer-12h",
                                if s.dock_prayer_12h { "النظام: 12 ساعة (ص/م)" } else { "النظام: 24 ساعة" },
                                s.dock_prayer_12h,
                                Box::new(|cx| {
                                    cx.defer(|cx| {
                                        crate::settings::update(cx, |st| st.dock_prayer_12h = !st.dock_prayer_12h);
                                        prayer_state::recompute_now(cx);
                                        super::host::refresh_widget_places(cx);
                                    });
                                }),
                            ))
                            .child(toggle_chip(
                                "prayer-alerts",
                                if s.dock_prayer_alerts { "تنبيهات الأذان: مفعّل" } else { "تنبيهات الأذان: معطّل" },
                                s.dock_prayer_alerts,
                                Box::new(|cx| {
                                    crate::settings::update(cx, |st| st.dock_prayer_alerts = !st.dock_prayer_alerts);
                                }),
                            )),
                    )
                    // Hijri offset
                    .child(
                        v_flex()
                            .w_full()
                            .items_end()
                            .gap(px(5.))
                            .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child("تصحيح التاريخ الهجري (أيام)"))
                            .child(hijri_row),
                    ),
            )
            .into_any_element()
    }
}

impl Render for PrayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.keep_left_to_right(true);
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let pal = super::panel::palette(cx);
        let look = Look::of(pal);
        let fallback = self.popup.as_ref().is_none_or(|g| g.fallback());
        let fill = glass_watch::dock_panel_fill(look.dark, fallback);
        let frame = match self.anim {
            None => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
            Some((t, opening)) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
        };
        if !frame.done {
            window.request_animation_frame();
        }
        let content = match self.tab {
            Tab::Times => self.render_times_tab(&look, cx),
            Tab::Adhkar => self.render_adhkar_tab(&look, cx),
            Tab::Settings => self.render_settings_tab(&look, cx),
        };
        let font = super::host::dock_font(cx);

        div()
            .id("prayer-panel")
            .relative()
            .size_full()
            .when_some(font, |d, f| d.font_family(f))
            .bg(fill)
            .text_color(look.pal.text().hsla())
            .text_size(px(13.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|me, ev: &KeyDownEvent, _, cx| me.handle_key_down(ev, cx)))
            .child(
                v_flex()
                    .size_full()
                    .px(px(16.))
                    .py(px(14.))
                    .gap(px(10.))
                    .opacity(frame.opacity)
                    .mt(px(frame.drop_px))
                    .child(self.render_header(&look, cx))
                    .child(content),
            )
            .into_any_element()
    }
}
