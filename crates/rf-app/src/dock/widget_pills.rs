//! Shared movable Dock pills for the upgraded Weather widget (Image 2 & Image 4) and the
//! always-Arabic Prayer Times & Adhkar widget (Image 1, Awqat Salaat style).
//!
//! Both pills can sit on either the Left island (`LeftStart`, `Left`) or the Right island
//! (`Right`, `RightEnd`) and open their respective HyperGlass flyouts anchored to whichever
//! island currently hosts them.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::*;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};
use rf_win::weather::{self, Observation};

use super::backdrop::IslandGlass;
use super::host::{Kind, MonId};
use super::look::Palette;
use super::plan;
use super::prayer_state;
use super::weather_state;
use super::weather_text;
use super::weather_view::weather_badge_icon;
use crate::settings::{DockWidgetPlace, Settings};

/// Width of the 2-column Arabic Prayer Times Dock pill in 24-hour mode (dock units, horizontal).
pub const PRAYER_PILL_W: f32 = 96.0;
/// Wider pill width when 12-hour Arabic AM/PM (`ص` / `م`) is enabled so `12:19 م` fits cleanly.
pub const PRAYER_PILL_W_12H: f32 = 108.0;
/// Height of the Prayer Times pill when the dock stands vertically on a side edge.
pub const PRAYER_PILL_VERT_H: f32 = 44.0;
/// Horizontal padding inside a standalone Weather pill (dock units, both sides combined).
pub const WEATHER_PILL_PAD_X: f32 = 12.0;
/// Gap between a widget pill and neighbouring island controls.
pub const WIDGET_GAP: f32 = 8.0;

/// Active weather observation from `WeatherStore`, falling back to `fallback` if provided.
pub fn current_weather(fallback: Option<Observation>, cx: &App) -> Option<Observation> {
    weather_state::observation(cx).or(fallback)
}

/// Weather placement from Settings (`DockWidgetPlace::Left` default).
pub fn weather_place(cx: &App) -> DockWidgetPlace {
    cx.try_global::<Settings>().map_or(DockWidgetPlace::Left, |s| s.dock_weather_place)
}

/// Prayer Times placement from Settings (`DockWidgetPlace::Left` default).
pub fn prayer_place(cx: &App) -> DockWidgetPlace {
    cx.try_global::<Settings>().map_or(DockWidgetPlace::Left, |s| s.dock_prayer_place)
}

/// Formatted Dock temperature text (`"36°C"` / `"97°F"` when state line is shown, or `"36°"`).
pub fn dock_temp_text(o: Observation, fahrenheit: bool, with_unit: bool) -> String {
    if with_unit {
        weather::temp_unit_text_in(o.temp_c, fahrenheit)
    } else {
        o.text_in(fahrenheit)
    }
}

/// Width (in dock units) of the Weather pill in horizontal mode (including internal padding).
/// Returns `0.0` when there is no weather observation to show.
pub fn weather_pill_width(obs: Option<Observation>, fahrenheit: bool, show_state: bool, allow_state: bool) -> f32 {
    let Some(o) = obs else { return 0.0 };
    let words = (show_state && allow_state).then(|| weather_text::code_label(o.code)).flatten();
    let temp = dock_temp_text(o, fahrenheit, words.is_some());
    plan::weather_width_lines(&temp, words) + WEATHER_PILL_PAD_X
}

/// Width (in dock units) of the Prayer Times pill on a horizontal dock (`0.0` when hidden).
pub fn prayer_pill_width(cx: &App) -> f32 {
    if prayer_state::live(cx).is_some() {
        if cx.try_global::<Settings>().is_some_and(|s| s.dock_prayer_12h) {
            PRAYER_PILL_W_12H
        } else {
            PRAYER_PILL_W
        }
    } else {
        0.0
    }
}

/// Extra length added to a side island by widgets placed at a specific `DockWidgetPlace` slot
/// on the home dock (horizontal or vertical).
pub fn slot_extra_length(
    slot: DockWidgetPlace,
    home: bool,
    vertical: bool,
    weather_fallback: Option<Observation>,
    allow_weather_state: bool,
    cx: &App,
) -> f32 {
    if !home {
        return 0.0;
    }
    let s = cx.try_global::<Settings>();
    let fah = s.is_some_and(|s| s.dock_weather_fahrenheit);
    let show_state = s.is_none_or(|s| s.dock_weather_show_state);

    let mut total = 0.0f32;
    if prayer_place(cx) == slot {
        let w = if vertical { PRAYER_PILL_VERT_H } else { prayer_pill_width(cx) };
        if w > 0.0 {
            total += w + WIDGET_GAP;
        }
    }
    if weather_place(cx) == slot {
        let obs = current_weather(weather_fallback, cx);
        let w = if vertical {
            if obs.is_some() { 38.0 } else { 0.0 }
        } else {
            weather_pill_width(obs, fah, show_state, allow_weather_state)
        };
        if w > 0.0 {
            total += w + WIDGET_GAP;
        }
    }
    total
}

/// Dock-unit length for the standalone HyperGlass Left Widget Island shown at the leading screen
/// corner when Start/search are merged into the Middle island (`dock_merge_left = true` and not
/// `dock_unified`). Returns `0.0` when neither Weather nor Prayer Times is placed on the left.
pub fn standalone_left_width(vertical: bool, cx: &App) -> f32 {
    let s = cx.try_global::<Settings>();
    let fah = s.is_some_and(|s| s.dock_weather_fahrenheit);
    let show_state = s.is_none_or(|s| s.dock_weather_show_state);
    let w_place = weather_place(cx);
    let p_place = prayer_place(cx);

    let mut widths: Vec<f32> = Vec::new();
    for slot in [DockWidgetPlace::LeftStart, DockWidgetPlace::Left] {
        if w_place == slot {
            let obs = current_weather(None, cx);
            let w = if vertical {
                if obs.is_some() { 38.0 } else { 0.0 }
            } else {
                weather_pill_width(obs, fah, show_state, true)
            };
            if w > 0.0 {
                widths.push(w);
            }
        }
        if p_place == slot {
            let w = if vertical { PRAYER_PILL_VERT_H } else { prayer_pill_width(cx) };
            if w > 0.0 {
                widths.push(w);
            }
        }
    }
    if widths.is_empty() {
        return 0.0;
    }
    let content: f32 = widths.iter().sum::<f32>() + WIDGET_GAP * widths.len().saturating_sub(1) as f32;
    plan::SIDE_PAD * 2.0 + content
}

/// Standalone HyperGlass island anchored at the leading screen corner for Weather + Prayer Times
/// whenever `dock_merge_left` merges Start & Search into the Middle island.
pub struct WidgetIsland {
    glass: Rc<RefCell<IslandGlass>>,
    mon: MonId,
}

impl WidgetIsland {
    pub fn new(glass: Rc<RefCell<IslandGlass>>, mon: MonId) -> Self {
        Self { glass, mon }
    }
}

impl Render for WidgetIsland {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.keep_left_to_right(true);
        let (pal, fallback) = super::host::frame_palette(&self.glass, window);
        let k = super::host::side_size_on(self.mon, cx);
        let edge = super::host::dock_edge(cx);
        let vertical = edge.is_vertical();
        let line = super::host::bar_line_side(cx);
        let w_place = weather_place(cx);
        let p_place = prayer_place(cx);
        let obs = current_weather(None, cx);
        let mon = self.mon;

        // Keep host layout width in sync if Weather/Prayer loaded or changed length.
        let wanted = standalone_left_width(vertical, cx);
        if (super::host::left_widgets_width_on(self.mon, cx) - wanted).abs() > 0.5 {
            cx.spawn(async move |_, cx| {
                let _ = cx.update(super::host::sync_left_widgets);
            })
            .detach();
        }

        let mut pills: Vec<AnyElement> = Vec::new();
        for slot in [DockWidgetPlace::LeftStart, DockWidgetPlace::Left] {
            if w_place == slot {
                if let Some(o) = obs {
                    pills.push(
                        weather_pill_el("dock-standalone-weather", mon, o, pal, k, vertical, true, 1.0, cx)
                            .into_any_element(),
                    );
                }
            }
            if p_place == slot {
                if let Some(el) = prayer_pill_el("dock-standalone-prayer", mon, pal, k, vertical, cx) {
                    pills.push(el.into_any_element());
                }
            }
        }

        let snow = (crate::seasonal::on_dock(cx) && !self.glass.borrow().merged() && !super::snow_strip::covers(self.mon, cx))
            .then(|| crate::seasonal::snow_cap(None, rf_win::dock::layout::radius() * k, pal.mix < 0.5));
        let menu_glass = self.glass.clone();

        super::host::island_box(pal, fallback, k, line)
            .children(snow)
            .relative()
            .on_mouse_up(MouseButton::Right, move |_, _, cx| {
                cx.stop_propagation();
                if let Some((x, y)) = rf_win::dock::panel::cursor() {
                    super::island_menu::open(
                        super::island_menu::MenuRequest {
                            kind: Kind::Left,
                            spot: super::island_menu::Spot::Glass,
                            mon,
                            offered: Vec::new(),
                            tray: false,
                            anchor_x: if super::host::vertical(cx) { y as f32 } else { x as f32 },
                            glass: menu_glass.clone(),
                            ime: None,
                        },
                        cx,
                    );
                }
            })
            .on_mouse_down(MouseButton::Left, |ev: &MouseDownEvent, _, _| {
                if ev.click_count >= 2 {
                    crate::shell::keylayer::toggle_show_desktop();
                }
            })
            .child(
                h_flex()
                    .size_full()
                    .when(!vertical, |d| d.px(px(plan::SIDE_PAD * k)).gap(px(WIDGET_GAP * k)).items_center().justify_center())
                    .when(vertical, |d| d.flex_col().py(px(plan::SIDE_PAD * k)).gap(px(WIDGET_GAP * k)).items_center().justify_center())
                    .children(pills),
            )
    }
}

/// Renders the upgraded Weather Dock pill (Image 2: colorful icon + bold `36°C` + `Mostly sunny` state).
/// Clicking opens the rich HyperGlass Weather flyout anchored to whichever island hosts it.
#[allow(clippy::too_many_arguments)]
pub fn weather_pill_el(
    id: &'static str,
    mon: MonId,
    obs: Observation,
    pal: Palette,
    k: f32,
    vertical: bool,
    allow_state: bool,
    alpha: f32,
    cx: &App,
) -> Stateful<Div> {
    let s = cx.try_global::<Settings>();
    let fah = s.is_some_and(|s| s.dock_weather_fahrenheit);
    let show_state = s.is_none_or(|s| s.dock_weather_show_state) && allow_state && !vertical;
    let words = show_state.then(|| weather_text::code_label(obs.code)).flatten();
    let temp = dock_temp_text(obs, fah, words.is_some());
    let pic = plan::weather_picture(obs.code, obs.is_day);
    let dark_glass = pal.mix < 0.5;
    let open = super::panel::open_on(mon, cx) == Some(super::panel::WEATHER);
    let hover = pal.hover_fill().hsla();
    let pressed = pal.press_plate().hsla();
    let secondary = pal.text_secondary().hsla();
    let column_w = plan::weather_text_width(&temp, words);

    let icon_el = weather_badge_icon(pic, (plan::WEATHER_ICON + 2.0) * k, dark_glass);
    let text_el: AnyElement = match words {
        Some(w) => v_flex()
            .w(px(column_w * k))
            .flex_shrink_0()
            .overflow_hidden()
            .child(
                div()
                    .text_size(px(13. * k))
                    .line_height(px(16. * k))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(pal.text().hsla())
                    .child(temp),
            )
            .child(
                div()
                    .text_size(px(10.5 * k))
                    .line_height(px(13.5 * k))
                    .text_color(secondary)
                    .truncate()
                    .child(w),
            )
            .into_any_element(),
        None => div()
            .text_size(px(13. * k))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(pal.text().hsla())
            .child(temp)
            .into_any_element(),
    };

    div()
        .id(id)
        .flex_shrink_0()
        .flex()
        .when(!vertical, |d| {
            d.h(px(36. * k))
                .px(px((WEATHER_PILL_PAD_X / 2.0) * k))
                .gap(px(plan::WEATHER_TEXT_GAP * k))
                .items_center()
        })
        .when(vertical, |d| d.flex_col().py(px(3. * k)).gap(px(2. * k)).items_center().justify_center())
        .rounded(px(8. * k))
        .opacity(alpha)
        .cursor_pointer()
        .when(open, |d| d.bg(hover))
        .hover(move |st| st.bg(hover))
        .active(move |st| st.bg(pressed))
        .child(icon_el)
        .child(text_el)
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            super::tray_tip::press(cx);
            cx.stop_propagation();
        })
        .on_click(move |ev, _, cx| {
            if super::left::is_left_click(ev) {
                super::panel::toggle_weather_on(mon, cx);
            }
        })
}

/// Renders the always-Arabic 2-column Prayer Times Dock pill (exact Reference Image 1 style:
/// `العصر / 15:20` beside `بعد / 00:27`). Clicking opens the Arabic Prayer Times & Adhkar flyout.
pub fn prayer_pill_el(
    id: &'static str,
    mon: MonId,
    pal: Palette,
    k: f32,
    vertical: bool,
    cx: &App,
) -> Option<Stateful<Div>> {
    let live = prayer_state::live(cx)?;
    let look = super::panel_parts::Look::of(pal);
    let open = super::panel::open_on(mon, cx) == Some(super::panel::PRAYER);
    let hover = pal.hover_fill().hsla();
    let pressed = pal.press_plate().hsla();
    let text = pal.text().hsla();
    let secondary = pal.text_secondary().hsla();
    let accent = look.accent;
    let subtle_bg: Hsla = pal.field_fill().hsla();
    let imminent_bg: Hsla = accent.opacity(if look.dark { 0.18 } else { 0.15 });
    let imminent_border: Hsla = accent.opacity(if look.dark { 0.45 } else { 0.38 });

    let name_color = if live.imminent || open { accent } else { text };
    let countdown = live.countdown_hm();

    let pill = if vertical {
        v_flex()
            .id(id)
            .w_full()
            .h(px(PRAYER_PILL_VERT_H * k))
            .items_center()
            .justify_center()
            .rounded(px(8. * k))
            .cursor_pointer()
            .when(open, |d| d.bg(hover))
            .when(live.imminent && !open, |d| d.bg(imminent_bg).border_1().border_color(imminent_border))
            .hover(move |st| st.bg(hover))
            .active(move |st| st.bg(pressed))
            .child(div().text_size(px(10.5 * k)).line_height(px(13. * k)).font_weight(FontWeight::SEMIBOLD).text_color(name_color).child(live.next_name_ar))
            .child(div().text_size(px(10. * k)).line_height(px(12.5 * k)).text_color(secondary).child(countdown))
    } else {
        // 2-column Awqat Salaat pill (Arabic RTL reading: Prayer Name + Time on Right, "بعد" + Countdown on Left)
        let pill_w = if cx.try_global::<Settings>().is_some_and(|s| s.dock_prayer_12h) {
            PRAYER_PILL_W_12H
        } else {
            PRAYER_PILL_W
        };
        h_flex()
            .id(id)
            .w(px(pill_w * k))
            .h(px(36. * k))
            .px(px(7. * k))
            .gap(px(10. * k))
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .rounded(px(9. * k))
            .cursor_pointer()
            .bg(if open { hover } else if live.imminent { imminent_bg } else { subtle_bg })
            .when(live.imminent && !open, |d| d.border_1().border_color(imminent_border))
            .hover(move |st| st.bg(hover))
            .active(move |st| st.bg(pressed))
            // Left column: بعد / 00:27
            .child(
                v_flex()
                    .items_center()
                    .justify_center()
                    .child(div().text_size(px(10.5 * k)).line_height(px(14.5 * k)).text_color(secondary).child("بعد"))
                    .child(
                        div()
                            .text_size(px(10.5 * k))
                            .line_height(px(13.5 * k))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if live.imminent { accent } else { text })
                            .child(countdown),
                    ),
            )
            // Right column: العصر / 15:20
            .child(
                v_flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_size(px(11. * k))
                            .line_height(px(14.5 * k))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(name_color)
                            .child(live.next_name_ar),
                    )
                    .child(
                        div()
                            .text_size(px(10.5 * k))
                            .line_height(px(13.5 * k))
                            .text_color(secondary)
                            .child(live.next_time_text.clone()),
                    ),
            )
    };

    Some(
        pill.on_mouse_down(MouseButton::Left, |_, _, cx| {
            super::tray_tip::press(cx);
            cx.stop_propagation();
        })
        .on_click(move |ev, _, cx| {
            if super::left::is_left_click(ev) {
                super::panel::toggle_prayer_on(mon, cx);
            }
        }),
    )
}
