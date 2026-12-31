//! Rich HyperGlass Weather Dock flyout modeled on Windows 11 modern Weather flyouts:
//! - Overview: Saved-city pill strip, Current Weather hero, Next 24h smooth area temperature
//!   curve with 3-hour slots & precipitation %, and 10-day forecast with color-graded min-max
//!   range bars & current-temp dot.
//! - Day Detail drill-down: 10-day circular date strip, interactive hoverable hourly temperature
//!   curve with floating readout, 3x2 Day Details card (Sunrise, Sunset, UV Index, Wind, Gusts,
//!   Rain), and scrollable Hour-by-hour list.
//! - Locations Manager: live Open-Meteo geocoding city search, Current position card, and
//!   Saved cities list with reorder and delete.
//! - Inline Quick Settings: Dock placement (Far left / Left island / Right / Hidden), Show
//!   weather state toggle, Celsius/Fahrenheit toggle, and Colored weather toggle.

use std::time::Instant;

use chrono::NaiveDate;
use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::weather::{self, FullForecast, GeoPlace, HourlyPoint};

use super::panel_parts::Look;
use super::plan::{self, WeatherPicture};
use super::weather_state::{self, PRIMARY_KEY};
use super::weather_text;
use crate::glass_watch::{self, PopupGlass};
use crate::settings::{DockWidgetPlace, Settings};
use crate::t;

pub const WIDTH: f32 = 426.0;
pub const HEIGHT: f32 = 626.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Screen {
    Overview,
    DayDetail(usize),
    Locations,
    Settings,
}

pub struct WeatherView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    focus: FocusHandle,
    screen: Screen,
    /// Hovered/inspected point index on the Overview 24h curve.
    hover_24h: Option<usize>,
    /// Hovered/inspected point index on the Day Detail hourly curve.
    hover_day_h: Option<usize>,
    /// Live search input inside `Screen::Locations`.
    search_query: String,
    search_focused: bool,
    search_results: Vec<GeoPlace>,
    searching: bool,
    search_gen: u64,
}

impl WeatherView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            focus: cx.focus_handle(),
            screen: Screen::Overview,
            hover_24h: None,
            hover_day_h: None,
            search_query: String::new(),
            search_focused: false,
            search_results: Vec::new(),
            searching: false,
            search_gen: 0,
        }
    }

    pub fn desired_size(&self) -> (f32, f32) {
        (WIDTH, HEIGHT)
    }

    pub fn on_open(&mut self, _dark: bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.hover_24h = None;
        self.hover_day_h = None;
        self.search_focused = false;
        if weather_state::active_forecast(cx).is_none() {
            if let Some(s) = cx.try_global::<Settings>() {
                if !weather_state::has_source(s) {
                    self.screen = Screen::Locations;
                } else {
                    weather_state::refresh_now(cx);
                }
            }
        }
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
        self.hover_24h = None;
        self.hover_day_h = None;
        self.search_focused = false;
        cx.notify();
    }

    fn trigger_city_search(&mut self, cx: &mut Context<Self>) {
        let q = self.search_query.trim().to_string();
        self.search_gen = self.search_gen.wrapping_add(1);
        let seq = self.search_gen;
        if q.chars().count() < 2 {
            self.search_results.clear();
            self.searching = false;
            cx.notify();
            return;
        }
        self.searching = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_executor()
                .spawn(async move { weather::search_cities(&q, 7, "en").unwrap_or_default() })
                .await;
            let _ = this.update(cx, |me, cx| {
                if me.search_gen == seq {
                    me.searching = false;
                    me.search_results = results;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        if key == "escape" {
            cx.stop_propagation();
            if self.screen != Screen::Overview {
                self.screen = Screen::Overview;
                self.search_focused = false;
                cx.notify();
            } else {
                cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
            }
            return;
        }
        if self.screen == Screen::Locations && self.search_focused {
            if key == "backspace" {
                cx.stop_propagation();
                self.search_query.pop();
                self.trigger_city_search(cx);
            } else if key == "enter" {
                cx.stop_propagation();
                if let Some(first) = self.search_results.first().cloned() {
                    self.search_query.clear();
                    self.search_results.clear();
                    self.search_focused = false;
                    weather_state::add_saved_city(first, true, cx);
                    self.screen = Screen::Overview;
                    cx.notify();
                }
            } else if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                if let Some(ch) = ev.keystroke.key_char.as_deref() {
                    if !ch.is_empty() && !ch.chars().all(|c| c.is_control()) {
                        cx.stop_propagation();
                        self.search_query.push_str(ch);
                        self.trigger_city_search(cx);
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------ Overview Screen (Images 3 & 4)

    fn render_overview(&self, look: &Look, fc: Option<&FullForecast>, s: &Settings, cx: &mut Context<Self>) -> AnyElement {
        let fah = s.dock_weather_fahrenheit;
        let hour_12 = s.dock_weather_12h;
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let card_bg = look.pal.field_fill().hsla();
        let card_border = look.pal.separator().hsla().opacity(0.65);
        let hover = look.pal.hover_fill().hsla();
        let sky_blue: Hsla = look.accent;
        let active_key = weather_state::active_key(cx);
        let city_title = {
            let label = weather_state::active_city_label(cx);
            if label.is_empty() { t!("Hava durumu").to_string() } else { label }
        };
        let updated_sub = match fc {
            Some(f) if weather_state::active_is_current_position(cx) => {
                format!("{}, {}", t!("Mevcut konum"), format_clock_hhmm(&f.updated_time, hour_12))
            }
            Some(f) if !f.updated_time.is_empty() => format!("Updated {}", format_clock_hhmm(&f.updated_time, hour_12)),
            _ => String::new(),
        };

        // Top Header: City title + Updated time on left; Locations, Refresh, Settings on right
        let header = h_flex()
            .w_full()
            .items_start()
            .justify_between()
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(20.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(text)
                            .truncate()
                            .child(city_title),
                    )
                    .when(!updated_sub.is_empty(), |d| {
                        d.child(div().text_size(px(11.5)).text_color(muted).child(updated_sub))
                    }),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .child(icon_btn("w-btn-loc", L::MapPin, look, cx.listener(|me, _, _, cx| {
                        me.screen = Screen::Locations;
                        me.search_focused = true;
                        cx.notify();
                    })))
                    .child(icon_btn("w-btn-ref", L::RefreshCw, look, cx.listener(|_, _, _, cx| {
                        weather_state::refresh_now(cx);
                    })))
                    .child(icon_btn("w-btn-set", L::Settings, look, cx.listener(|me, _, _, cx| {
                        me.screen = Screen::Settings;
                        cx.notify();
                    }))),
            );

        // Horizontal Saved Cities Pill Strip (Image 4: Perugia ◎ 12° | Spoleto 14° | London 9° | Toronto 4°)
        let has_primary = !s.dock_weather_city.trim().is_empty() || s.dock_weather_location;
        let show_pills = has_primary || !s.weather_saved_cities.is_empty();
        let pills_strip = show_pills.then(|| {
            let mut row = h_flex().w_full().gap(px(6.)).overflow_x_hidden();
            if has_primary {
                let selected = active_key.is_empty();
                let name = cx
                    .try_global::<weather_state::WeatherStore>()
                    .map(|st| st.primary_name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| {
                        let c = s.dock_weather_city.trim();
                        if c.is_empty() { t!("Mevcut konum").to_string() } else { c.to_string() }
                    });
                let p_fc = weather_state::forecast_for(PRIMARY_KEY, cx);
                let is_pos = cx.try_global::<weather_state::WeatherStore>().is_some_and(|st| st.primary_is_location);
                row = row.child(city_pill(
                    "w-pill-primary",
                    &name,
                    is_pos,
                    p_fc.as_ref().map(|f| f.observation),
                    fah,
                    selected,
                    look,
                    cx.listener(|me, _, _, cx| {
                        me.hover_24h = None;
                        weather_state::select_city(String::new(), cx);
                        cx.notify();
                    }),
                ));
            }
            for (idx, city) in s.weather_saved_cities.iter().take(5).enumerate() {
                let selected = active_key.eq_ignore_ascii_case(&city.name);
                let c_fc = weather_state::forecast_for(&city.name, cx);
                let c_name = city.name.clone();
                row = row.child(city_pill(
                    ("w-pill-city", idx),
                    &city.name,
                    false,
                    c_fc.as_ref().map(|f| f.observation),
                    fah,
                    selected,
                    look,
                    cx.listener(move |me, _, _, cx| {
                        me.hover_24h = None;
                        weather_state::select_city(c_name.clone(), cx);
                        cx.notify();
                    }),
                ));
            }
            row
        });

        let Some(fc) = fc else {
            let loading = cx.try_global::<weather_state::WeatherStore>().is_some_and(|st| st.loading);
            return v_flex()
                .w_full()
                .flex_1()
                .gap(px(12.))
                .child(header)
                .children(pills_strip)
                .child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .child(Icon::new(L::CloudSun).size(px(40.)).text_color(sky_blue))
                        .child(div().text_size(px(13.5)).text_color(muted).child(if loading {
                            "Loading forecast…"
                        } else {
                            "Add a city or enable Windows Location to see live weather"
                        }))
                        .child(
                            div()
                                .id("w-empty-add")
                                .px(px(14.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .bg(look.accent)
                                .text_color(look.on_accent)
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .child(t!("Konumlar"))
                                .on_click(cx.listener(|me, _, _, cx| {
                                    me.screen = Screen::Locations;
                                    me.search_focused = true;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element();
        };

        // Current Weather Hero (Image 4: Large weather icon + 12° + Partly cloudy / H 13° L 8° · Feels like 9° / 55% precipitation)
        let obs = fc.observation;
        let pic = plan::weather_picture(obs.code, obs.is_day);
        let cond_text = weather_text::code_label(obs.code).unwrap_or("");
        let today = fc.daily.first();
        let hl_line = match today {
            Some(d) => format!(
                "H {}  L {}  ·  {} {}",
                weather::temp_text_in(d.temp_max_c, fah),
                weather::temp_text_in(d.temp_min_c, fah),
                t!("Hissedilen"),
                weather::temp_text_in(fc.feels_like_c, fah),
            ),
            None => format!("{} {}", t!("Hissedilen"), weather::temp_text_in(fc.feels_like_c, fah)),
        };
        let precip_line = format!("{}% {}  ·  {} km/h", fc.precip_prob, t!("yağış"), fc.wind_kmh.round() as i32);

        let hero = h_flex()
            .w_full()
            .items_center()
            .gap(px(14.))
            .py(px(2.))
            .child(weather_badge_icon(pic, 44.0, look.dark))
            .child(
                div()
                    .text_size(px(42.))
                    .line_height(px(46.))
                    .font_weight(FontWeight::LIGHT)
                    .text_color(text)
                    .child(obs.text_in(fah)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(cond_text))
                    .child(div().text_size(px(12.)).text_color(muted).child(hl_line))
                    .child(div().text_size(px(12.)).text_color(muted).child(precip_line)),
            );

        // Next 24 Hours Card (Curve + 8 three-hour columns)
        let next_24: Vec<HourlyPoint> = fc.next_24_hours().into_iter().cloned().collect();
        let (min_24, max_24) = next_24.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), h| {
            (lo.min(h.temp_c), hi.max(h.temp_c))
        });
        let range_24_label = if min_24.is_finite() && max_24.is_finite() {
            format!("{} to {}", weather::temp_text_in(min_24, fah), weather::temp_text_in(max_24, fah))
        } else {
            String::new()
        };

        let me_entity = cx.entity();
        let curve_24 = render_temp_curve(
            next_24.clone(),
            fah,
            hour_12,
            self.hover_24h,
            look.dark,
            look.accent,
            look.pal,
            78.0,
            move |idx, cx| {
                me_entity.update(cx, |v, cx| {
                    if v.hover_24h != idx {
                        v.hover_24h = idx;
                        cx.notify();
                    }
                });
            },
        );

        let mut slots_24 = h_flex().w_full().justify_between().pt(px(6.));
        for slot_i in 0..8usize {
            let idx = (slot_i * 3).min(next_24.len().saturating_sub(1));
            if let Some(hp) = next_24.get(idx) {
                let lbl = if slot_i == 0 { "Now".to_string() } else { format_slot_hour(&hp.hour_label, hour_12) };
                let hp_pic = plan::weather_picture(hp.code, hp.is_day);
                slots_24 = slots_24.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .gap(px(3.))
                        .child(div().text_size(px(10.5)).text_color(muted).child(lbl))
                        .child(weather_badge_icon(hp_pic, 18.0, look.dark))
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(text)
                                .child(weather::temp_text_in(hp.temp_c, fah)),
                        )
                        .child(
                            div()
                                .h(px(13.))
                                .text_size(px(10.))
                                .text_color(sky_blue)
                                .child(if hp.precip_prob >= 5 { format!("{}%", hp.precip_prob) } else { String::new() }),
                        ),
                );
            }
        }

        let card_24h = v_flex()
            .w_full()
            .p(px(12.))
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .gap(px(4.))
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Önümüzdeki 24 saat")))
                    .child(div().text_size(px(11.5)).text_color(muted).child(range_24_label)),
            )
            .child(curve_24)
            .child(slots_24);

        // 10-Day Forecast Card (Image 4: Day | Icon | Precip% | Lo | Color range bar | Hi | >)
        let (g_lo, g_hi) = fc.global_temp_bounds();
        let mut days_col = v_flex().w_full().gap(px(2.));
        for (i, d) in fc.daily.iter().enumerate() {
            let day_label = format_day_short(&d.date, i == 0);
            let d_pic = plan::weather_picture(d.code, true);
            let cur_marker = (i == 0).then_some(obs.temp_c);
            days_col = days_col.child(
                h_flex()
                    .id(("w-day-row", i))
                    .w_full()
                    .h(px(34.))
                    .px(px(6.))
                    .rounded(px(8.))
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .hover(move |st| st.bg(hover))
                    .on_click(cx.listener(move |me, _, _, cx| {
                        me.hover_day_h = None;
                        me.screen = Screen::DayDetail(i);
                        cx.notify();
                    }))
                    .child(div().w(px(54.)).text_size(px(12.5)).font_weight(if i == 0 { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).text_color(text).child(day_label))
                    .child(div().w(px(22.)).flex().justify_center().child(weather_badge_icon(d_pic, 18.0, look.dark)))
                    .child(
                        div()
                            .w(px(30.))
                            .text_size(px(11.))
                            .text_color(sky_blue)
                            .child(if d.precip_prob_max >= 5 { format!("{}%", d.precip_prob_max) } else { String::new() }),
                    )
                    .child(div().w(px(28.)).text_right().text_size(px(12.)).text_color(muted).child(weather::temp_text_in(d.temp_min_c, fah)))
                    .child(range_bar(d.temp_min_c, d.temp_max_c, g_lo, g_hi, cur_marker, look.dark))
                    .child(div().w(px(28.)).text_right().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(weather::temp_text_in(d.temp_max_c, fah)))
                    .child(Icon::new(L::ChevronRight).size(px(12.)).text_color(muted.opacity(0.7))),
            );
        }

        let card_10d = v_flex()
            .w_full()
            .p(px(12.))
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .gap(px(6.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("10 günlük tahmin")))
            .child(days_col);

        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(header)
            .children(pills_strip)
            .child(
                div()
                    .id("weather-overview-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(2.))
                    .child(v_flex().w_full().gap(px(10.)).child(hero).child(card_24h).child(card_10d)),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------ Day Detail Screen (Image 5)

    fn render_day_detail(&self, day_idx: usize, look: &Look, fc: &FullForecast, s: &Settings, cx: &mut Context<Self>) -> AnyElement {
        let fah = s.dock_weather_fahrenheit;
        let hour_12 = s.dock_weather_12h;
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let card_bg = look.pal.field_fill().hsla();
        let card_border = look.pal.separator().hsla().opacity(0.65);
        let hover = look.pal.hover_fill().hsla();
        let sky_blue: Hsla = look.accent;
        let idx = day_idx.min(fc.daily.len().saturating_sub(1));
        let Some(day) = fc.daily.get(idx) else {
            return div().into_any_element();
        };
        let city_title = weather_state::active_city_label(cx);

        // Header: ← City + Updated HH:MM + Refresh / Settings
        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(icon_btn("w-det-back", L::ArrowLeft, look, cx.listener(|me, _, _, cx| {
                        me.screen = Screen::Overview;
                        cx.notify();
                    })))
                    .child(
                        v_flex()
                            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(city_title))
                            .when(!fc.updated_time.is_empty(), |d| {
                                d.child(div().text_size(px(11.)).text_color(muted).child(format!("Updated {}", format_clock_hhmm(&fc.updated_time, hour_12))))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(icon_btn("w-det-ref", L::RefreshCw, look, cx.listener(|_, _, _, cx| {
                        weather_state::refresh_now(cx);
                    })))
                    .child(icon_btn("w-det-set", L::Settings, look, cx.listener(|me, _, _, cx| {
                        me.screen = Screen::Settings;
                        cx.notify();
                    }))),
            );

        // 10-day horizontal circular selector strip (Image 5: Sat 14 .. Mon 23)
        let mut strip = h_flex().w_full().justify_between().gap(px(2.));
        for (i, d) in fc.daily.iter().take(10).enumerate() {
            let (dow, num) = split_dow_day(&d.date);
            let sel = i == idx;
            strip = strip.child(
                v_flex()
                    .id(("w-dstrip", i))
                    .flex_1()
                    .items_center()
                    .gap(px(3.))
                    .py(px(3.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(move |st| st.bg(hover))
                    .on_click(cx.listener(move |me, _, _, cx| {
                        me.hover_day_h = None;
                        me.screen = Screen::DayDetail(i);
                        cx.notify();
                    }))
                    .child(div().text_size(px(10.5)).text_color(muted).child(dow))
                    .child(
                        div()
                            .size(px(26.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(sel, |el| el.bg(sky_blue))
                            .text_size(px(12.))
                            .font_weight(if sel { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if sel { look.on_accent } else { text })
                            .child(num),
                    ),
            );
        }

        // Day hero summary
        let day_long = format_day_long(&day.date, idx == 0);
        let d_pic = plan::weather_picture(day.code, true);
        let cond = weather_text::code_label(day.code).unwrap_or("");
        let feels_range = format!(
            "{} {} to {}",
            t!("Hissedilen"),
            weather::temp_text_in(day.feels_min_c, fah),
            weather::temp_text_in(day.feels_max_c, fah),
        );
        let day_hero = v_flex()
            .w_full()
            .gap(px(6.))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(day_long))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(12.))
                    .child(weather_badge_icon(d_pic, 38.0, look.dark))
                    .child(
                        h_flex()
                            .items_baseline()
                            .gap(px(6.))
                            .child(div().text_size(px(34.)).font_weight(FontWeight::LIGHT).text_color(text).child(weather::temp_text_in(day.temp_max_c, fah)))
                            .child(div().text_size(px(18.)).text_color(muted).child(weather::temp_text_in(day.temp_min_c, fah))),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .gap(px(1.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(cond))
                            .child(div().text_size(px(11.5)).text_color(muted).child(feels_range))
                            .child(div().text_size(px(11.5)).text_color(muted).child(format!("{}% {}", day.precip_prob_max, t!("yağış")))),
                    ),
            );

        // Hourly temperature curve for this day
        let day_hours: Vec<HourlyPoint> = fc.hours_for_day(&day.date).into_iter().cloned().collect();
        let me_entity = cx.entity();
        let curve = render_temp_curve(
            day_hours.clone(),
            fah,
            hour_12,
            self.hover_day_h,
            look.dark,
            look.accent,
            look.pal,
            82.0,
            move |h_idx, cx| {
                me_entity.update(cx, |v, cx| {
                    if v.hover_day_h != h_idx {
                        v.hover_day_h = h_idx;
                        cx.notify();
                    }
                });
            },
        );
        let mut slots = h_flex().w_full().justify_between().pt(px(6.));
        for slot_i in 0..8usize {
            let h_i = (slot_i * 3).min(day_hours.len().saturating_sub(1));
            if let Some(hp) = day_hours.get(h_i) {
                let hp_pic = plan::weather_picture(hp.code, hp.is_day);
                slots = slots.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .gap(px(3.))
                        .child(div().text_size(px(10.)).text_color(muted).child(format_slot_hour(&hp.hour_label, hour_12)))
                        .child(weather_badge_icon(hp_pic, 16.0, look.dark))
                        .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(weather::temp_text_in(hp.temp_c, fah))),
                );
            }
        }
        let hourly_card = v_flex()
            .w_full()
            .p(px(12.))
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .gap(px(4.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Saatlik sıcaklık")))
            .child(curve)
            .child(slots);

        // 3x2 Day Details Card (Image 5: Sunrise, Sunset, UV Index / Wind, Gusts, Rain)
        let detail_cell = |icon: L, label: &'static str, value: String| {
            v_flex()
                .flex_1()
                .gap(px(2.))
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(5.))
                        .child(Icon::new(icon).size(px(12.)).text_color(muted))
                        .child(div().text_size(px(11.)).text_color(muted).child(label)),
                )
                .child(div().pl(px(17.)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(value))
        };
        let details_card = v_flex()
            .w_full()
            .p(px(12.))
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .gap(px(10.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Gün ayrıntıları")))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(detail_cell(L::Sun, t!("Gün doğumu"), format_clock_hhmm(&day.sunrise, hour_12)))
                    .child(detail_cell(L::Sunset, t!("Gün batımı"), format_clock_hhmm(&day.sunset, hour_12)))
                    .child(detail_cell(L::Sparkles, t!("UV İndeksi"), format!("{:.1}", day.uv_max))),
            )
            .child(
                h_flex()
                    .w_full()
                    .gap(px(8.))
                    .child(detail_cell(L::Activity, t!("Rüzgâr"), format!("{} km/h", day.wind_max_kmh.round() as i32)))
                    .child(detail_cell(L::Activity, t!("Sağanak rüzgâr"), format!("{} km/h", day.gusts_max_kmh.round() as i32)))
                    .child(detail_cell(L::CloudRain, t!("Yağmur"), format!("{:.1} mm", day.precip_sum_mm))),
            );

        // Hour by hour breakdown
        let mut hbh_rows = v_flex().w_full().gap(px(2.));
        for hp in &day_hours {
            let hp_pic = plan::weather_picture(hp.code, hp.is_day);
            let hp_cond = weather_text::code_label(hp.code).unwrap_or("");
            hbh_rows = hbh_rows.child(
                h_flex()
                    .w_full()
                    .h(px(28.))
                    .px(px(4.))
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().w(px(if hour_12 { 58. } else { 42. })).text_size(px(11.5)).text_color(muted).child(format_clock_hhmm(&hp.hour_label, hour_12)))
                    .child(weather_badge_icon(hp_pic, 15.0, look.dark))
                    .child(div().flex_1().text_size(px(11.5)).text_color(text).truncate().child(hp_cond))
                    .child(
                        div()
                            .w(px(34.))
                            .text_right()
                            .text_size(px(11.))
                            .text_color(sky_blue)
                            .child(if hp.precip_prob >= 5 { format!("{}%", hp.precip_prob) } else { String::new() }),
                    )
                    .child(div().w(px(34.)).text_right().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(weather::temp_text_in(hp.temp_c, fah))),
            );
        }
        let hbh_card = v_flex()
            .w_full()
            .p(px(12.))
            .rounded(px(12.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .gap(px(6.))
            .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Saat saat")))
            .child(hbh_rows);

        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(header)
            .child(strip)
            .child(
                div()
                    .id("weather-detail-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(2.))
                    .child(v_flex().w_full().gap(px(10.)).child(day_hero).child(hourly_card).child(details_card).child(hbh_card)),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------ Locations Screen (Image 6)

    fn render_locations(&self, look: &Look, s: &Settings, cx: &mut Context<Self>) -> AnyElement {
        let fah = s.dock_weather_fahrenheit;
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let card_bg: Hsla = look.pal.field_fill().hsla();
        let card_border: Hsla = look.pal.separator().hsla().opacity(0.65);
        let hover = look.pal.hover_fill().hsla();
        let sky_blue: Hsla = look.accent;

        let header = h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(icon_btn("w-loc-back", L::ArrowLeft, look, cx.listener(|me, _, _, cx| {
                        me.screen = Screen::Overview;
                        me.search_focused = false;
                        cx.notify();
                    })))
                    .child(
                        v_flex()
                            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Konumlar")))
                            .child(div().text_size(px(11.)).text_color(muted).child(t!("Mevcut konum ve kayıtlı şehirler"))),
                    ),
            )
            .child(icon_btn("w-loc-set", L::Settings, look, cx.listener(|me, _, _, cx| {
                me.screen = Screen::Settings;
                me.search_focused = false;
                cx.notify();
            })));

        // Search input box (Image 6: underlined accent search field)
        let search_box = div()
            .id("w-loc-search-box")
            .w_full()
            .h(px(36.))
            .px(px(12.))
            .rounded(px(8.))
            .bg(card_bg)
            .border_1()
            .border_color(if self.search_focused { sky_blue } else { card_border })
            .flex()
            .items_center()
            .justify_between()
            .cursor_text()
            .on_click(cx.listener(|me, _, window, cx| {
                me.search_focused = true;
                window.focus(&me.focus, cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .text_size(px(13.))
                    .text_color(if self.search_query.is_empty() { muted } else { text })
                    .child(if self.search_query.is_empty() {
                        t!("Şehir ara…").to_string()
                    } else {
                        format!("{}{}", self.search_query, if self.search_focused { "|" } else { "" })
                    }),
            )
            .child(Icon::new(L::Search).size(px(14.)).text_color(muted));

        let search_list = (!self.search_results.is_empty() || self.searching).then(|| {
            let mut col = v_flex().w_full().gap(px(4.));
            if self.searching {
                col = col.child(div().px_2().text_size(px(11.5)).text_color(muted).child("Searching…"));
            }
            for (i, place) in self.search_results.iter().enumerate() {
                let cloned = place.clone();
                col = col.child(
                    h_flex()
                        .id(("w-sr-hit", i))
                        .w_full()
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(9.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(card_border)
                        .items_center()
                        .justify_between()
                        .cursor_pointer()
                        .hover(move |st| st.bg(hover))
                        .on_click(cx.listener(move |me, _, _, cx| {
                            me.search_query.clear();
                            me.search_results.clear();
                            me.search_focused = false;
                            weather_state::add_saved_city(cloned.clone(), true, cx);
                            me.screen = Screen::Overview;
                            cx.notify();
                        }))
                        .child(
                            v_flex()
                                .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(place.name.clone()))
                                .child(div().text_size(px(11.)).text_color(muted).child(place.subtitle())),
                        )
                        .child(Icon::new(L::Plus).size(px(14.)).text_color(sky_blue)),
                );
            }
            col
        });

        // Current position card
        let primary_fc = weather_state::forecast_for(PRIMARY_KEY, cx);
        let primary_label = cx
            .try_global::<weather_state::WeatherStore>()
            .map(|st| st.primary_name.clone())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| {
                let c = s.dock_weather_city.trim();
                if c.is_empty() { t!("Mevcut konum").to_string() } else { c.to_string() }
            });
        let primary_card = h_flex()
            .id("w-loc-current")
            .w_full()
            .px(px(12.))
            .py(px(10.))
            .rounded(px(10.))
            .bg(card_bg)
            .border_1()
            .border_color(card_border)
            .items_center()
            .justify_between()
            .cursor_pointer()
            .hover(move |st| st.bg(hover))
            .on_click(cx.listener(|me, _, _, cx| {
                weather_state::select_city(String::new(), cx);
                me.screen = Screen::Overview;
                cx.notify();
            }))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(10.))
                    .child(weather_badge_icon(
                        primary_fc.as_ref().map_or(WeatherPicture::CloudSun, |f| plan::weather_picture(f.observation.code, f.observation.is_day)),
                        22.0,
                        look.dark,
                    ))
                    .child(
                        v_flex()
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(primary_label))
                            .child(div().text_size(px(11.)).text_color(muted).child(t!("Mevcut konum"))),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_size(px(15.)).font_weight(FontWeight::MEDIUM).text_color(text).child(
                        primary_fc.as_ref().map_or_else(|| "—".to_string(), |f| f.observation.text_in(fah)),
                    ))
                    .child(Icon::new(L::ChevronRight).size(px(13.)).text_color(muted)),
            );

        // Saved cities list with reorder ↑/↓ and delete ×
        let mut saved_col = v_flex().w_full().gap(px(6.));
        let total = s.weather_saved_cities.len();
        for (i, city) in s.weather_saved_cities.iter().enumerate() {
            let c_fc = weather_state::forecast_for(&city.name, cx);
            let sub = match (city.region.trim(), city.country.trim()) {
                ("", c) => c.to_string(),
                (r, "") => r.to_string(),
                (r, c) if r.eq_ignore_ascii_case(c) => c.to_string(),
                (r, c) => format!("{r}, {c}"),
            };
            let name_sel = city.name.clone();
            let name_del = city.name.clone();
            saved_col = saved_col.child(
                h_flex()
                    .id(("w-loc-saved", i))
                    .w_full()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(10.))
                    .bg(card_bg)
                    .border_1()
                    .border_color(card_border)
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .hover(move |st| st.bg(hover))
                    .child(
                        h_flex()
                            .id(("w-loc-saved-open", i))
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(10.))
                            .cursor_pointer()
                            .on_click(cx.listener(move |me, _, _, cx| {
                                weather_state::select_city(name_sel.clone(), cx);
                                me.screen = Screen::Overview;
                                cx.notify();
                            }))
                            .child(weather_badge_icon(
                                c_fc.as_ref().map_or(WeatherPicture::Cloud, |f| plan::weather_picture(f.observation.code, f.observation.is_day)),
                                22.0,
                                look.dark,
                            ))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(text).truncate().child(city.name.clone()))
                                    .child(div().text_size(px(11.)).text_color(muted).truncate().child(sub)),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(4.))
                            .child(div().text_size(px(15.)).font_weight(FontWeight::MEDIUM).text_color(text).mr(px(4.)).child(
                                c_fc.as_ref().map_or_else(|| "—".to_string(), |f| f.observation.text_in(fah)),
                            ))
                            .when(i > 0, |d| {
                                d.child(tiny_btn(("w-up", i), L::ChevronUp, look, cx.listener(move |_, _, _, cx| {
                                    weather_state::move_saved_city(i, -1, cx);
                                    cx.notify();
                                })))
                            })
                            .when(i + 1 < total, |d| {
                                d.child(tiny_btn(("w-dn", i), L::ChevronDown, look, cx.listener(move |_, _, _, cx| {
                                    weather_state::move_saved_city(i, 1, cx);
                                    cx.notify();
                                })))
                            })
                            .child(tiny_btn(("w-rm", i), L::X, look, cx.listener(move |_, _, _, cx| {
                                weather_state::remove_saved_city(&name_del, cx);
                                cx.notify();
                            }))),
                    ),
            );
        }

        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .gap(px(10.))
            .child(header)
            .child(search_box)
            .child(
                div()
                    .id("weather-loc-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .pr(px(2.))
                    .child(
                        v_flex()
                            .w_full()
                            .gap(px(10.))
                            .children(search_list)
                            .child(
                                v_flex()
                                    .w_full()
                                    .gap(px(6.))
                                    .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child(t!("Mevcut konum")))
                                    .child(primary_card),
                            )
                            .when(!s.weather_saved_cities.is_empty(), |d| {
                                d.child(
                                    v_flex()
                                        .w_full()
                                        .gap(px(6.))
                                        .child(div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child(t!("Kayıtlı şehirler")))
                                        .child(saved_col),
                                )
                            }),
                    ),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------ Inline Quick Settings

    fn render_settings(&self, look: &Look, s: &Settings, cx: &mut Context<Self>) -> AnyElement {
        let text = look.pal.text().hsla();
        let muted = look.pal.text_secondary().hsla();
        let card_bg: Hsla = look.pal.field_fill().hsla();
        let card_border: Hsla = look.pal.separator().hsla().opacity(0.65);
        let hover = look.pal.hover_fill().hsla();
        let accent = look.accent;
        let accent_bg = accent.opacity(0.2);

        let header = h_flex()
            .w_full()
            .items_center()
            .gap_2()
            .child(icon_btn("w-set-back", L::ArrowLeft, look, cx.listener(|me, _, _, cx| {
                me.screen = Screen::Overview;
                cx.notify();
            })))
            .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).text_color(text).child(t!("Hava durumu")));

        let places = [
            (DockWidgetPlace::LeftStart, t!("Sol ada (Başlat öncesi)")),
            (DockWidgetPlace::Left, t!("Sol ada (Arama sonrası)")),
            (DockWidgetPlace::Right, t!("Sağ ada (Tepsi öncesi)")),
            (DockWidgetPlace::RightEnd, t!("Sağ ada (Saat yanı)")),
            (DockWidgetPlace::Hidden, t!("Gizli")),
        ];
        let mut place_grid = div().w_full().flex().flex_wrap().gap(px(6.));
        for (i, (pl, lbl)) in places.into_iter().enumerate() {
            let active = s.dock_weather_place == pl;
            place_grid = place_grid.child(
                div()
                    .id(("w-place-opt", i))
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if active { accent } else { card_border })
                    .bg(if active { accent_bg } else { card_bg })
                    .hover(move |st| st.bg(hover))
                    .text_size(px(12.))
                    .text_color(text)
                    .child(lbl)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.defer(move |cx| {
                            crate::settings::update(cx, |st| st.dock_weather_place = pl);
                            super::host::refresh_widget_places(cx);
                        });
                        cx.notify();
                    })),
            );
        }

        let toggle_row = |id: &'static str, title: &'static str, on: bool, f: Box<dyn Fn(&mut App)>| {
            h_flex()
                .id(id)
                .w_full()
                .px(px(12.))
                .py(px(10.))
                .rounded(px(10.))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .items_center()
                .justify_between()
                .cursor_pointer()
                .hover(move |st| st.bg(hover))
                .on_click(move |_, _, cx| f(cx))
                .child(div().text_size(px(12.5)).text_color(text).child(title))
                .child(
                    div()
                        .px(px(8.))
                        .py(px(3.))
                        .rounded_full()
                        .bg(if on { accent } else { card_border })
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if on { look.on_accent } else { muted })
                        .child(if on { t!("Açık") } else { t!("Kapalı") }),
                )
        };

        v_flex()
            .w_full()
            .flex_1()
            .gap(px(12.))
            .child(header)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(muted).child(t!("Hava durumu konumu")))
                    .child(place_grid),
            )
            .child(toggle_row(
                "w-set-state",
                t!("Dock'ta hava durumunu yazıyla göster"),
                s.dock_weather_show_state,
                Box::new(|cx| {
                    cx.defer(|cx| {
                        crate::settings::update(cx, |st| st.dock_weather_show_state = !st.dock_weather_show_state);
                        super::host::refresh_widget_places(cx);
                    });
                }),
            ))
            .child(toggle_row(
                "w-set-12h",
                t!("Hava durumunda 12 saat biçimi (AM/PM)"),
                s.dock_weather_12h,
                Box::new(|cx| {
                    crate::settings::update(cx, |st| st.dock_weather_12h = !st.dock_weather_12h);
                }),
            ))
            .child(toggle_row(
                "w-set-fah",
                t!("Fahrenheit kullan"),
                s.dock_weather_fahrenheit,
                Box::new(|cx| {
                    crate::settings::update(cx, |st| st.dock_weather_fahrenheit = !st.dock_weather_fahrenheit);
                }),
            ))
            .child(toggle_row(
                "w-set-col",
                t!("Renkli hava durumu"),
                s.dock_weather_colors,
                Box::new(|cx| {
                    crate::settings::update(cx, |st| st.dock_weather_colors = !st.dock_weather_colors);
                }),
            ))
            .child(toggle_row(
                "w-set-loc",
                t!("Konumumu kullan"),
                s.dock_weather_location,
                Box::new(|cx| {
                    crate::settings::update(cx, |st| st.dock_weather_location = !st.dock_weather_location);
                    weather_state::start_or_reload(cx);
                }),
            ))
            .into_any_element()
    }
}

impl Render for WeatherView {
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

        let s = cx.global::<Settings>().clone();
        let fc = weather_state::active_forecast(cx);
        let body = match self.screen {
            Screen::Overview => self.render_overview(&look, fc.as_ref(), &s, cx),
            Screen::DayDetail(i) => match fc.as_ref() {
                Some(f) => self.render_day_detail(i, &look, f, &s, cx),
                None => self.render_overview(&look, None, &s, cx),
            },
            Screen::Locations => self.render_locations(&look, &s, cx),
            Screen::Settings => self.render_settings(&look, &s, cx),
        };

        let font = super::host::dock_font(cx);

        div()
            .id("weather-panel")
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
                    .p(px(16.))
                    .opacity(frame.opacity)
                    .mt(px(frame.drop_px))
                    .child(body),
            )
            .into_any_element()
    }
}

// ------------------------------------------------------------------ Shared Visual Primitives

fn icon_btn(
    id: &'static str,
    icon: L,
    look: &Look,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = look.pal.hover_fill().hsla();
    let pressed = look.pal.pressed_fill().hsla();
    div()
        .id(id)
        .size(px(28.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .active(move |s| s.bg(pressed))
        .child(Icon::new(icon).size(px(14.)).text_color(look.pal.text_secondary().hsla()))
        .on_click(on_click)
}

fn tiny_btn(
    id: impl Into<ElementId>,
    icon: L,
    look: &Look,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let hover = look.pal.hover_fill().hsla();
    div()
        .id(id)
        .size(px(22.))
        .rounded(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(Icon::new(icon).size(px(12.)).text_color(look.pal.text_secondary().hsla()))
        .on_click(on_click)
}

#[allow(clippy::too_many_arguments)]
fn city_pill(
    id: impl Into<ElementId>,
    name: &str,
    is_current: bool,
    obs: Option<weather::Observation>,
    fahrenheit: bool,
    selected: bool,
    look: &Look,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let bg: Hsla = if selected {
        look.accent.opacity(if look.dark { 0.18 } else { 0.14 })
    } else {
        look.pal.field_fill().hsla()
    };
    let border: Hsla = if selected { look.accent.opacity(0.65) } else { look.pal.separator().hsla().opacity(0.6) };
    let hover = look.pal.hover_fill().hsla();
    let pic = obs.map_or(WeatherPicture::CloudSun, |o| plan::weather_picture(o.code, o.is_day));
    let temp = obs.map_or_else(|| "—".to_string(), |o| o.text_in(fahrenheit));
    v_flex()
        .id(id)
        .min_w(px(66.))
        .max_w(px(94.))
        .px(px(9.))
        .py(px(5.))
        .rounded(px(10.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .on_click(on_click)
        .child(
            h_flex()
                .items_center()
                .gap(px(3.))
                .child(div().text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(look.pal.text().hsla()).truncate().child(name.to_string()))
                .when(is_current, |d| d.child(Icon::new(L::Crosshair).size(px(9.)).text_color(look.pal.text_secondary().hsla()))),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(4.))
                .child(weather_badge_icon(pic, 13.0, look.dark))
                .child(div().text_size(px(11.)).text_color(look.pal.text_secondary().hsla()).child(temp)),
        )
}

/// Multi-tone colorful weather icon used across the Dock pill and Weather flyout.
pub fn weather_badge_icon(pic: WeatherPicture, size: f32, dark: bool) -> AnyElement {
    let (icon, color_hex) = match (pic, dark) {
        (WeatherPicture::Sun, true) => (L::Sun, 0xFBBF24),
        (WeatherPicture::Sun, false) => (L::Sun, 0xD97706),
        (WeatherPicture::CloudSun, true) => (L::CloudSun, 0xF59E0B),
        (WeatherPicture::CloudSun, false) => (L::CloudSun, 0xD97706),
        (WeatherPicture::Moon, true) => (L::Moon, 0xFDE047),
        (WeatherPicture::Moon, false) => (L::Moon, 0x4F46E5),
        (WeatherPicture::CloudMoon, true) => (L::CloudMoon, 0xCBD5E1),
        (WeatherPicture::CloudMoon, false) => (L::CloudMoon, 0x475569),
        (WeatherPicture::Cloud, true) => (L::Cloud, 0xE2E8F0),
        (WeatherPicture::Cloud, false) => (L::Cloud, 0x64748B),
        (WeatherPicture::Fog, true) => (L::CloudFog, 0x94A3B8),
        (WeatherPicture::Fog, false) => (L::CloudFog, 0x64748B),
        (WeatherPicture::Drizzle, true) => (L::CloudDrizzle, 0x60A5FA),
        (WeatherPicture::Drizzle, false) => (L::CloudDrizzle, 0x2563EB),
        (WeatherPicture::Rain, true) => (L::CloudRain, 0x38BDF8),
        (WeatherPicture::Rain, false) => (L::CloudRain, 0x0284C7),
        (WeatherPicture::Snow, true) => (L::CloudSnow, 0xBAE6FD),
        (WeatherPicture::Snow, false) => (L::CloudSnow, 0x0284C7),
        (WeatherPicture::Thunder, true) => (L::CloudLightning, 0xFACC15),
        (WeatherPicture::Thunder, false) => (L::CloudLightning, 0xCA8A04),
        (WeatherPicture::Hail, true) => (L::CloudHail, 0x93C5FD),
        (WeatherPicture::Hail, false) => (L::CloudHail, 0x2563EB),
    };
    Icon::new(icon).size(px(size)).text_color(rgb(color_hex)).into_any_element()
}

/// Proportional color-coded min-max temperature range bar (Image 4: 10-day forecast).
fn range_bar(min_c: f32, max_c: f32, g_lo: f32, g_hi: f32, current_c: Option<f32>, dark: bool) -> AnyElement {
    let span = (g_hi - g_lo).max(1.0);
    let left_frac = ((min_c - g_lo) / span).clamp(0.0, 0.94);
    let right_frac = ((max_c - g_lo) / span).clamp(left_frac + 0.06, 1.0);
    let track = if dark { rgba(0xFFFFFF1C) } else { rgba(0x00000018) };
    let mid_c = (min_c + max_c) * 0.5;
    let bar_hex = if mid_c <= 2.0 {
        0x38BDF8
    } else if mid_c <= 10.0 {
        0x22D3EE
    } else if mid_c <= 18.0 {
        0x34D399
    } else if mid_c <= 26.0 {
        0xFBBF24
    } else {
        0xFB923C
    };
    let dot_frac = current_c.map(|c| ((c - g_lo) / span).clamp(left_frac, right_frac));

    div()
        .relative()
        .flex_1()
        .h(px(5.))
        .rounded_full()
        .bg(track)
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(left_frac))
                .w(relative((right_frac - left_frac).max(0.05)))
                .rounded_full()
                .bg(rgb(bar_hex)),
        )
        .when_some(dot_frac, |d, f| {
            d.child(
                div()
                    .absolute()
                    .top(px(-1.5))
                    .left(relative(f))
                    .ml(px(-4.))
                    .size(px(8.))
                    .rounded_full()
                    .bg(gpui::white())
                    .border_1()
                    .border_color(rgba(0x0F172ACC)),
            )
        })
        .into_any_element()
}

/// Interactive smooth translucent-area temperature curve rendered natively via GPUI `canvas`
/// (matching Reference Images 3, 4, and 5).
fn render_temp_curve(
    points: Vec<HourlyPoint>,
    fahrenheit: bool,
    hour_12: bool,
    hovered: Option<usize>,
    dark: bool,
    accent: Hsla,
    pal: super::look::Palette,
    height_px: f32,
    on_hover: impl Fn(Option<usize>, &mut App) + 'static,
) -> AnyElement {
    let n = points.len();
    let tip_bg = glass_watch::dock_panel_fill(dark, true);
    let tip_border = pal.separator().hsla();
    let tip_text = pal.text().hsla();
    let tooltip_el = hovered.and_then(|idx| points.get(idx).map(|hp| (idx, hp))).map(|(idx, hp)| {
        let cond = weather_text::code_label(hp.code).unwrap_or("");
        let label = format!("{} · {} · {}", format_clock_hhmm(&hp.hour_label, hour_12), weather::temp_unit_text_in(hp.temp_c, fahrenheit), cond);
        let frac: f32 = if n > 1 { idx as f32 / (n - 1) as f32 } else { 0.5 };
        div()
            .absolute()
            .top(px(2.))
            .when(frac < 0.55, |d| d.left(relative((frac + 0.02f32).min(0.45f32))))
            .when(frac >= 0.55, |d| d.right(relative((1.0f32 - frac + 0.02f32).min(0.45f32))))
            .px(px(8.))
            .py(px(3.))
            .rounded(px(6.))
            .bg(tip_bg)
            .border_1()
            .border_color(tip_border)
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(tip_text)
            .child(label)
    });

    let on_hover_rc = std::rc::Rc::new(on_hover);
    let hover_cb = on_hover_rc.clone();
    let leave_cb = on_hover_rc;
    let count_for_move = n;

    div()
        .relative()
        .w_full()
        .h(px(height_px))
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    if points.len() < 2 {
                        return;
                    }
                    let x0 = f32::from(bounds.origin.x) + 4.0;
                    let y0 = f32::from(bounds.origin.y) + 12.0;
                    let w = (f32::from(bounds.size.width) - 8.0).max(1.0);
                    let h = (f32::from(bounds.size.height) - 18.0).max(1.0);
                    let bottom_y = y0 + h;

                    let (lo, hi) = points.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), p| {
                        (a.min(p.temp_c), b.max(p.temp_c))
                    });
                    let span = (hi - lo).max(2.0);
                    let step_x = w / (points.len() - 1) as f32;

                    let coords: Vec<Point<Pixels>> = points
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let x = x0 + i as f32 * step_x;
                            let norm = ((p.temp_c - lo) / span).clamp(0.0, 1.0);
                            let y = bottom_y - norm * h;
                            point(px(x), px(y))
                        })
                        .collect();

                    // Layered translucent area fill under the curve using the active RustyFiles theme accent
                    let bands = [
                        (0.00f32, 0.34f32, accent.opacity(if dark { 0.24 } else { 0.20 })),
                        (0.30, 0.72, accent.opacity(if dark { 0.13 } else { 0.10 })),
                        (0.68, 1.00, accent.opacity(if dark { 0.05 } else { 0.04 })),
                    ];
                    for (t_top, t_bot, col) in bands {
                        let mut poly = Vec::with_capacity(coords.len() * 2);
                        for pt in &coords {
                            let py = f32::from(pt.y);
                            poly.push(point(pt.x, px(py + (bottom_y - py) * t_top)));
                        }
                        for pt in coords.iter().rev() {
                            let py = f32::from(pt.y);
                            poly.push(point(pt.x, px(py + (bottom_y - py) * t_bot)));
                        }
                        let mut fill = PathBuilder::fill();
                        fill.add_polygon(&poly, true);
                        if let Ok(path) = fill.build() {
                            window.paint_path(path, col);
                        }
                    }

                    // Crisp stroke along the temperature curve in the active theme accent
                    let stroke_col: Hsla = accent;
                    let mut stroke = PathBuilder::stroke(px(2.0));
                    stroke.move_to(coords[0]);
                    for &pt in &coords[1..] {
                        stroke.line_to(pt);
                    }
                    if let Ok(path) = stroke.build() {
                        window.paint_path(path, stroke_col);
                    }

                    // Hover vertical hairline + glowing indicator dot
                    if let Some(idx) = hovered.and_then(|i| coords.get(i).copied()) {
                        let line_col = if dark { rgba(0xFFFFFF44) } else { rgba(0x0F172A33) };
                        let mut vline = PathBuilder::stroke(px(1.0));
                        vline.move_to(point(idx.x, px(y0 - 4.0)));
                        vline.line_to(point(idx.x, px(bottom_y)));
                        if let Ok(path) = vline.build() {
                            window.paint_path(path, line_col);
                        }
                        window.paint_quad(gpui::fill(
                            Bounds::new(point(idx.x - px(4.0), idx.y - px(4.0)), size(px(8.0), px(8.0))),
                            stroke_col,
                        ).corner_radii(px(4.0)));
                    }

                    // Track hover pointer position over the chart
                    let cb = hover_cb.clone();
                    let lcb = leave_cb.clone();
                    window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                        if phase != DispatchPhase::Bubble || count_for_move < 2 {
                            return;
                        }
                        if bounds.contains(&ev.position) {
                            let rel = (f32::from(ev.position.x - bounds.origin.x) - 4.0) / (f32::from(bounds.size.width) - 8.0).max(1.0);
                            let idx = (rel.clamp(0.0, 1.0) * (count_for_move - 1) as f32).round() as usize;
                            cb(Some(idx), cx);
                        } else {
                            lcb(None, cx);
                        }
                    });
                },
            )
            .size_full(),
        )
        .children(tooltip_el)
        .into_any_element()
}

fn format_day_short(iso_date: &str, is_today: bool) -> String {
    if is_today {
        return "Today".to_string();
    }
    if let Ok(d) = NaiveDate::parse_from_str(iso_date, "%Y-%m-%d") {
        return d.format("%a %d").to_string();
    }
    iso_date.to_string()
}

fn format_day_long(iso_date: &str, is_today: bool) -> String {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date, "%Y-%m-%d") {
        if is_today {
            return format!("Today, {}", d.format("%B %-d"));
        }
        return d.format("%A, %B %-d").to_string();
    }
    iso_date.to_string()
}

fn split_dow_day(iso_date: &str) -> (String, String) {
    if let Ok(d) = NaiveDate::parse_from_str(iso_date, "%Y-%m-%d") {
        return (d.format("%a").to_string(), d.format("%-d").to_string());
    }
    (String::new(), iso_date.to_string())
}

/// Formats an `"HH:MM"` string in 12-hour AM/PM (`"7:16 AM"`, `"4:12 PM"`) when `hour_12` is true.
fn format_clock_hhmm(hhmm: &str, hour_12: bool) -> String {
    if !hour_12 {
        return hhmm.to_string();
    }
    let Some((h_str, m_str)) = hhmm.trim().split_once(':') else {
        return hhmm.to_string();
    };
    let (Ok(h24), Ok(min)) = (h_str.parse::<u32>(), m_str.parse::<u32>()) else {
        return hhmm.to_string();
    };
    if h24 >= 24 || min >= 60 {
        return hhmm.to_string();
    }
    let suffix = if h24 < 12 { "AM" } else { "PM" };
    let h12 = match h24 % 12 {
        0 => 12,
        h => h,
    };
    format!("{h12}:{min:02} {suffix}")
}

/// Compact hour label for the 8 horizontal 3-hour columns under the curve (`"12 AM"`, `"3 PM"`).
fn format_slot_hour(hhmm: &str, hour_12: bool) -> String {
    if !hour_12 {
        return hhmm.to_string();
    }
    let Some((h_str, _)) = hhmm.trim().split_once(':') else {
        return hhmm.to_string();
    };
    let Ok(h24) = h_str.parse::<u32>() else {
        return hhmm.to_string();
    };
    if h24 >= 24 {
        return hhmm.to_string();
    }
    let suffix = if h24 < 12 { "AM" } else { "PM" };
    let h12 = match h24 % 12 {
        0 => 12,
        h => h,
    };
    format!("{h12} {suffix}")
}

#[cfg(test)]
mod tests {
    use super::{format_clock_hhmm, format_slot_hour};

    #[test]
    fn weather_clock_formats_24h_and_12h_am_pm() {
        assert_eq!(format_clock_hhmm("07:16", false), "07:16");
        assert_eq!(format_clock_hhmm("00:00", true), "12:00 AM");
        assert_eq!(format_clock_hhmm("00:35", true), "12:35 AM");
        assert_eq!(format_clock_hhmm("07:16", true), "7:16 AM");
        assert_eq!(format_clock_hhmm("12:00", true), "12:00 PM");
        assert_eq!(format_clock_hhmm("15:45", true), "3:45 PM");
        assert_eq!(format_clock_hhmm("23:59", true), "11:59 PM");
        assert_eq!(format_slot_hour("00:00", true), "12 AM");
        assert_eq!(format_slot_hour("09:00", true), "9 AM");
        assert_eq!(format_slot_hour("12:00", true), "12 PM");
        assert_eq!(format_slot_hour("21:00", true), "9 PM");
    }
}
