//! Native Fluent / HyperGlass `Win+P` Display Switcher flyout (PC screen only, Duplicate,
//! Extend, Second screen only). Triggered by `Win+P` in Shell mode or `rustyfiles.exe --project`.
//! All Win32 `QueryDisplayConfig` / `SetDisplayConfig` calls run off the UI thread.

#[cfg(windows)]
mod win {
    use gpui::*;
    use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
    use rf_win::display_proj::{self, DisplayState, ProjectionMode};

    use crate::settings::{BackdropPref, Settings};
    use crate::t;
    use crate::theme::{self, Palette};

    /// CLI argument (`rustyfiles.exe --project`) to open the Display Switcher flyout directly.
    pub const LAUNCH_ARG: &str = "--project";

    const WIDTH: f32 = 344.0;
    const HEIGHT: f32 = 368.0;
    const MARGIN: f32 = 16.0;

    struct Host {
        window: Option<WindowHandle<DisplayFlyout>>,
        hwnd: isize,
        previous: isize,
    }
    impl Global for Host {}

    fn host(cx: &mut App) -> &mut Host {
        if !cx.has_global::<Host>() {
            cx.set_global(Host { window: None, hwnd: 0, previous: 0 });
        }
        cx.global_mut::<Host>()
    }

    /// Computes bottom-right (or bottom-left in RTL) flyout position within the monitor work area.
    pub(super) fn flyout_position(work: [f32; 4], width: f32, height: f32, margin: f32, rtl: bool) -> (f32, f32) {
        let [wx, wy, ww, wh] = work;
        let x = if rtl {
            wx + margin
        } else {
            (wx + ww - width - margin).max(wx + margin)
        };
        let y = (wy + wh - height - margin).max(wy + margin);
        (x.round(), y.round())
    }

    /// Windows `Win+P` behavior: opens the flyout if closed; if already open, brings it forward
    /// and advances the highlighted projection option to the next mode.
    pub fn toggle(cx: &mut App) {
        if let Some(w) = host(cx).window {
            let hwnd = host(cx).hwnd;
            if w.update(cx, |_, _, _| ()).is_ok() {
                if hwnd != 0 {
                    rf_win::window::bring_to_front(hwnd);
                }
                let _ = w.update(cx, |v, window, cx| {
                    v.cycle_next(window, cx);
                });
                return;
            }
            host(cx).window = None;
            host(cx).hwnd = 0;
        }
        open(cx);
    }

    /// Opens (or focuses) the Display Switcher flyout without cycling.
    pub fn open(cx: &mut App) {
        if let Some(w) = host(cx).window {
            let hwnd = host(cx).hwnd;
            if w.update(cx, |_, _, _| ()).is_ok() {
                if hwnd != 0 {
                    rf_win::window::bring_to_front(hwnd);
                }
                let _ = w.update(cx, |v, window, cx| v.refocus(window, cx));
                return;
            }
            host(cx).window = None;
            host(cx).hwnd = 0;
        }

        let previous = rf_win::window::foreground();
        let work = rf_win::look::win::work_area_at_cursor();
        let rtl = crate::i18n::active().is_rtl();
        let (x, y) = flyout_position(work, WIDTH, HEIGHT, MARGIN, rtl);
        let origin = point(px(x), px(y));
        let display_id = cx
            .displays()
            .into_iter()
            .find(|d| {
                let b = d.visible_bounds();
                (f32::from(b.origin.x) - work[0]).abs() < 2.0 && (f32::from(b.origin.y) - work[1]).abs() < 2.0
            })
            .map(|d| d.id());

        let backdrop = cx.try_global::<Settings>().map_or(BackdropPref::Mica, Settings::backdrop_in_use);
        let black = theme::black_popups();
        let glassy = backdrop == BackdropPref::Glass && crate::settings::glass_available() && !black;
        let opaque = black || theme::cleartype_solid();

        let bg = if opaque || backdrop == BackdropPref::Solid {
            WindowBackgroundAppearance::Opaque
        } else {
            match backdrop {
                BackdropPref::Acrylic => WindowBackgroundAppearance::Blurred,
                BackdropPref::MicaAlt => WindowBackgroundAppearance::MicaAltBackdrop,
                BackdropPref::Glass if glassy => WindowBackgroundAppearance::Transparent,
                BackdropPref::Mica | BackdropPref::Glass | BackdropPref::Solid => WindowBackgroundAppearance::MicaBackdrop,
            }
        };

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size(px(WIDTH), px(HEIGHT))))),
            display_id,
            titlebar: None,
            focus: true,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: theme::window_material(bg),
            ..Default::default()
        };

        let r = cx.open_window_sync(opts, move |window, cx| {
            let hwnd = theme::style_popup(window, cx, Palette::for_window(window).dark, false);
            if opaque {
                rf_win::window::set_rounded_no_border(hwnd);
                if black {
                    rf_win::window::set_border_color(hwnd, 0x0024_2424);
                }
            }
            if glassy {
                crate::glass::keep_out_of_capture(hwnd);
            }
            rf_win::window::bring_to_front(hwnd);
            cx.new(|cx| DisplayFlyout::new(hwnd, glassy, window, cx))
        });

        match r {
            Ok(w) => {
                let hwnd = w.read_with(cx, |v, _| v.hwnd).unwrap_or(0);
                let _ = w.update(cx, |_, window, cx| {
                    window.on_window_should_close(cx, |_, cx| {
                        cx.defer(|cx| close(true, cx));
                        false
                    });
                });
                let h = host(cx);
                h.window = Some(w);
                h.hwnd = hwnd;
                h.previous = previous;
            }
            Err(e) => log::warn!("display_flyout: window open failed: {e:#}"),
        }
    }

    pub fn close(restore_focus: bool, cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        let h = cx.global_mut::<Host>();
        let window = h.window.take();
        h.hwnd = 0;
        let prev = std::mem::take(&mut h.previous);
        if let Some(w) = window {
            let _ = w.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
        if restore_focus && prev != 0 && rf_win::window::exists(prev) {
            rf_win::window::bring_to_front_quietly(prev);
        }
    }

    pub fn shutdown(cx: &mut App) {
        close(false, cx);
    }

    struct DisplayFlyout {
        hwnd: isize,
        focus: FocusHandle,
        glass: Option<crate::glass_watch::PopupGlass>,
        _glass_watch: Option<Task<()>>,
        state: DisplayState,
        selected: ProjectionMode,
        applying: bool,
        error: Option<String>,
        _subs: Vec<Subscription>,
    }

    impl DisplayFlyout {
        fn new(hwnd: isize, glassy: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let glass = glassy.then(|| crate::glass_watch::PopupGlass::start_dock_panel_thin_rim(hwnd, Palette::for_window(window).dark, 8.0));
            let glass_watch = glass.is_some().then(|| crate::glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
            let act_sub = cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    cx.defer(|cx| close(false, cx));
                }
            });
            let mut this = Self {
                hwnd,
                focus,
                glass,
                _glass_watch: glass_watch,
                state: DisplayState::default(),
                selected: ProjectionMode::Extend,
                applying: false,
                error: None,
                _subs: vec![act_sub],
            };
            this.refresh_state(cx);
            this
        }

        fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            window.focus(&self.focus, cx);
            self.refresh_state(cx);
            cx.notify();
        }

        fn cycle_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            window.focus(&self.focus, cx);
            self.selected = self.selected.next();
            self.error = None;
            cx.notify();
        }

        fn refresh_state(&mut self, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let state = cx.background_executor().spawn(async { display_proj::query() }).await;
                let _ = this.update(cx, |v, cx| {
                    v.state = state;
                    if let Some(active) = state.active {
                        v.selected = active;
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        fn apply_mode(&mut self, mode: ProjectionMode, cx: &mut Context<Self>) {
            if self.applying {
                return;
            }
            self.selected = mode;
            self.applying = true;
            self.error = None;
            cx.notify();
            cx.spawn(async move |this, cx| {
                let res = cx
                    .background_executor()
                    .spawn(async move {
                        let applied = display_proj::apply(mode);
                        let state = display_proj::query();
                        (applied, state)
                    })
                    .await;
                let _ = this.update(cx, |v, cx| {
                    v.applying = false;
                    v.state = res.1;
                    match res.0 {
                        Ok(()) => {
                            v.error = None;
                            v.selected = res.1.active.unwrap_or(mode);
                            cx.defer(|cx| close(true, cx));
                        }
                        Err(e) => {
                            log::warn!("display_flyout: {e:#}");
                            v.error = Some(t!("Ekran modu değiştirilemedi. İkinci bir ekran bağlı olmayabilir.").to_string());
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
            match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.defer(|cx| close(true, cx));
                }
                "down" | "right" | "p" => {
                    self.selected = self.selected.next();
                    self.error = None;
                    cx.notify();
                }
                "up" | "left" => {
                    self.selected = self.selected.prev();
                    self.error = None;
                    cx.notify();
                }
                "tab" => {
                    self.selected = if ev.keystroke.modifiers.shift {
                        self.selected.prev()
                    } else {
                        self.selected.next()
                    };
                    self.error = None;
                    cx.notify();
                }
                "enter" | "space" => {
                    self.apply_mode(self.selected, cx);
                }
                _ => {}
            }
        }
    }

    fn mode_meta(mode: ProjectionMode) -> (L, &'static str, &'static str) {
        match mode {
            ProjectionMode::Internal => (
                L::Monitor,
                t!("Yalnızca bilgisayar ekranı"),
                t!("Yalnızca ana ekranda göster"),
            ),
            ProjectionMode::Clone => (
                L::Copy,
                t!("Çoğalt"),
                t!("Aynı görüntüyü iki ekranda göster"),
            ),
            ProjectionMode::Extend => (
                L::Columns2,
                t!("Uzat"),
                t!("Masaüstünü ekranlara genişlet"),
            ),
            ProjectionMode::External => (
                L::Cast,
                t!("Yalnızca ikinci ekran"),
                t!("Yalnızca harici ekranda göster"),
            ),
        }
    }

    impl Render for DisplayFlyout {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let dark = p.dark;
            let mut tint = p.window_bg;
            if !crate::settings::materials_available() || theme::cleartype_solid() || theme::black_popups() {
                tint.a = 1.0;
            }
            let surface_bg = self.glass.as_ref().map_or(tint, |g| p.popup_fill(rf_ui::look::Popup::Glass, Some(g)));

            let border_col = if dark { hsla(0.0, 0.0, 1.0, 0.13) } else { hsla(0.0, 0.0, 0.0, 0.11) };
            let hover_bg = if dark { hsla(0.0, 0.0, 1.0, 0.07) } else { hsla(0.0, 0.0, 0.0, 0.05) };
            let selected_bg = Hsla { a: if dark { 0.22 } else { 0.14 }, ..p.accent };
            let selected_border = Hsla { a: if dark { 0.52 } else { 0.42 }, ..p.accent };
            let icon_well = if dark { hsla(0.0, 0.0, 1.0, 0.08) } else { hsla(0.0, 0.0, 0.0, 0.06) };

            let display_badge = match self.state.connected_displays {
                0 => String::new(),
                1 => t!("1 ekran bağlı").to_string(),
                n => t!("{n} ekran bağlı").replace("{n}", &n.to_string()),
            };

            let cards = ProjectionMode::ALL.into_iter().map(|mode| {
                let (icon, title, desc) = mode_meta(mode);
                let is_selected = self.selected == mode;
                let is_active = self.state.active == Some(mode);
                let card_bg = if is_selected { selected_bg } else { transparent_black() };
                let card_border = if is_selected { selected_border } else { transparent_black() };
                let icon_bg = if is_selected { Hsla { a: 0.24, ..p.accent } } else { icon_well };
                let icon_fg = if is_selected { p.accent } else { p.text };

                h_flex()
                    .id(("proj-mode", mode.index()))
                    .w_full()
                    .h(px(54.0))
                    .px(px(10.0))
                    .gap(px(12.0))
                    .items_center()
                    .rounded(px(9.0))
                    .border_1()
                    .border_color(card_border)
                    .bg(card_bg)
                    .cursor_pointer()
                    .when(!is_selected, |d| d.hover(move |s| s.bg(hover_bg)))
                    .on_mouse_move(cx.listener(move |this, _, _, cx| {
                        if this.selected != mode {
                            this.selected = mode;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_mode(mode, cx);
                    }))
                    .child(
                        div()
                            .w(px(3.0))
                            .h(px(22.0))
                            .rounded(px(2.0))
                            .bg(if is_selected { p.accent } else { transparent_black() }),
                    )
                    .child(
                        div()
                            .size(px(34.0))
                            .flex_shrink_0()
                            .rounded(px(8.0))
                            .bg(icon_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(Icon::new(icon).size(px(17.0)).text_color(icon_fg)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(1.0))
                            .child(
                                h_flex()
                                    .gap(px(6.0))
                                    .items_center()
                                    .child(
                                        div()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .truncate()
                                            .child(title),
                                    )
                                    .when(is_active, |d| {
                                        d.child(
                                            h_flex()
                                                .px(px(6.0))
                                                .py(px(1.0))
                                                .rounded(px(99.0))
                                                .bg(Hsla { a: 0.22, ..p.accent })
                                                .gap(px(3.0))
                                                .items_center()
                                                .child(Icon::new(L::Check).size(px(10.0)).text_color(p.accent))
                                                .child(
                                                    div()
                                                        .text_size(px(10.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.accent)
                                                        .child(t!("Etkin")),
                                                ),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(p.text_secondary)
                                    .truncate()
                                    .child(desc),
                            ),
                    )
            });

            let root = v_flex()
                .id("display-flyout-root")
                .track_focus(&self.focus)
                .size_full()
                .rounded(theme::RADIUS)
                .border_1()
                .border_color(border_col)
                .bg(surface_bg)
                .overflow_hidden()
                .on_key_down(cx.listener(Self::on_key_down));

            root.child(
                v_flex()
                    .relative()
                    .size_full()
                    .px(px(14.0))
                    .py(px(12.0))
                    .gap(px(8.0))
                    // Header
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .gap(px(8.0))
                                    .items_center()
                                    .child(Icon::new(L::Projector).size(px(16.0)).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(p.text)
                                            .child(t!("Yansıt")),
                                    )
                                    .when(!display_badge.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .px(px(7.0))
                                                .py(px(2.0))
                                                .rounded(px(99.0))
                                                .bg(icon_well)
                                                .text_size(px(10.5))
                                                .text_color(p.text_secondary)
                                                .child(display_badge),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .id("proj-close")
                                    .size(px(26.0))
                                    .rounded(px(6.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(|_, _, cx| cx.defer(|cx| close(true, cx)))
                                    .child(Icon::new(L::X).size(px(13.0)).text_color(p.text_secondary)),
                            ),
                    )
                    // 4 Projection cards
                    .child(v_flex().w_full().gap(px(6.0)).children(cards))
                    // Optional inline error
                    .when_some(self.error.clone(), |d, err| {
                        d.child(
                            div()
                                .w_full()
                                .px(px(10.0))
                                .py(px(5.0))
                                .rounded(px(7.0))
                                .bg(Hsla { a: 0.16, ..p.danger })
                                .text_size(px(11.0))
                                .text_color(p.danger)
                                .truncate()
                                .child(err),
                        )
                    })
                    .child(div().flex_1())
                    // Footer with Display Settings shortcut
                    .child(
                        h_flex()
                            .w_full()
                            .pt(px(6.0))
                            .border_t_1()
                            .border_color(border_col)
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child(t!("↑↓ Seç · Enter Uygula")),
                            )
                            .child(
                                h_flex()
                                    .id("proj-display-settings")
                                    .px(px(8.0))
                                    .py(px(4.0))
                                    .rounded(px(6.0))
                                    .gap(px(5.0))
                                    .items_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover_bg))
                                    .on_click(|_, _, cx| {
                                        crate::dock::panel_parts::open_uri("ms-settings:display");
                                        cx.defer(|cx| close(false, cx));
                                    })
                                    .child(Icon::new(L::Settings2).size(px(12.0)).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.accent)
                                            .child(t!("Ekran ayarları")),
                                    ),
                            ),
                    ),
            )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::flyout_position;

        #[test]
        fn flyout_anchors_bottom_right_in_ltr_and_bottom_left_in_rtl() {
            let work = [0.0, 0.0, 1920.0, 1032.0];
            assert_eq!(flyout_position(work, 344.0, 368.0, 16.0, false), (1560.0, 648.0));
            assert_eq!(flyout_position(work, 344.0, 368.0, 16.0, true), (16.0, 648.0));
        }

        #[test]
        fn flyout_clamps_within_small_work_area() {
            let small = [100.0, 50.0, 300.0, 320.0];
            assert_eq!(flyout_position(small, 344.0, 368.0, 16.0, false), (116.0, 66.0));
        }
    }
}

#[cfg(windows)]
pub use win::{LAUNCH_ARG, open, shutdown, toggle};

#[cfg(not(windows))]
pub const LAUNCH_ARG: &str = "--project";
#[cfg(not(windows))]
pub fn open(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn toggle(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn shutdown(_cx: &mut gpui::App) {}
