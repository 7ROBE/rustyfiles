//! Native HyperGlass `Win+K` Cast & Wireless Display flyout.
//!
//! Backed by [`rf_win::cast`]: discovers Miracast / Wi-Fi Direct wireless displays, UPnP/DLNA TVs
//! & media receivers, and Bluetooth wireless audio receivers on demand, with 100% zero idle
//! overhead (all WinRT watchers stop immediately when the flyout closes).
//!
//! Respects HyperGlass (`PopupGlass::start_dock_panel_thin_rim` + `glass_watch::dock_panel_fill`),
//! custom app themes (`Palette::for_window`), solid/Mica/Acrylic fallback, RTL anchoring, and the
//! Settings choice `dock_own_cast` (default on; off falls back to Windows' Cast UI).

#[cfg(windows)]
mod win {
    use std::time::Duration;

    use futures::StreamExt as _;
    use gpui::*;
    use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
    use rf_win::cast::{CastDevice, CastKind, CastSnapshot, ConnectOutcome, Discovery};

    use crate::glass_watch::{self, PopupGlass};
    use crate::settings::{BackdropPref, Settings};
    use crate::t;
    use crate::theme::{self, Palette};

    /// CLI argument (`rustyfiles.exe --cast`) to open the HyperGlass Cast flyout directly.
    pub const LAUNCH_ARG: &str = "--cast";

    const WIDTH: f32 = 368.0;
    const HEIGHT: f32 = 420.0;
    const MARGIN: f32 = 16.0;
    const RIM_CAP: f32 = 8.0;
    const WINDOWS_CAST_URI: &str = "ms-settings-connectabledevices:devicediscovery";

    struct Host {
        window: Option<WindowHandle<CastFlyout>>,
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
    pub(super) fn flyout_position(work: [f32; 4], width: f32, height: f32, margin: f32, bottom_margin: f32, rtl: bool) -> (f32, f32) {
        let [wx, wy, ww, wh] = work;
        let x = if rtl {
            wx + margin
        } else {
            (wx + ww - width - margin).max(wx + margin)
        };
        let y = (wy + wh - height - bottom_margin).max(wy + margin);
        (x.round(), y.round())
    }

    /// Leaves room for a floating bottom Dock that does not reserve Windows work area.
    pub(super) fn bottom_clearance(work_bottom: f32, monitor_bottom: f32, dock_floating_bottom: bool) -> f32 {
        if dock_floating_bottom && (monitor_bottom - work_bottom).abs() < 4.0 {
            56.0
        } else {
            MARGIN
        }
    }

    /// Pure device subtitle builder (kind + connected/paired/battery badges) so UI copy is unit-tested.
    pub(super) fn device_subtitle(dev: &CastDevice) -> String {
        let kind = match dev.kind {
            CastKind::WirelessDisplay => t!("Kablosuz ekran"),
            CastKind::NetworkMedia => t!("Ağ ekranı / medya"),
            CastKind::WirelessAudio => t!("Kablosuz ses"),
        };
        let mut parts = vec![kind.to_string()];
        if dev.connected {
            parts.push(t!("Bağlı").to_string());
        } else if dev.paired && dev.kind != CastKind::WirelessAudio {
            parts.push(t!("Eşleştirildi").to_string());
        }
        if let Some(pct) = dev.battery {
            parts.push(format!("{}%", pct.min(100)));
        }
        parts.join(" · ")
    }

    fn device_icon(kind: CastKind) -> L {
        match kind {
            CastKind::WirelessDisplay => L::Cast,
            CastKind::NetworkMedia => L::Monitor,
            CastKind::WirelessAudio => L::Headphones,
        }
    }

    /// Toggles the Cast flyout: closes and restores focus if already open, otherwise opens it.
    pub fn toggle(cx: &mut App) {
        if let Some(w) = host(cx).window {
            if w.update(cx, |_, _, _| ()).is_ok() {
                close(true, cx);
                return;
            }
            host(cx).window = None;
            host(cx).hwnd = 0;
        }
        open(cx);
    }

    /// Opens (or brings forward and refocuses) the HyperGlass Cast flyout.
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
        let settings = cx.try_global::<Settings>();
        let dock_floating_bottom = settings.is_some_and(|s| {
            s.dock_enabled && !s.dock_autohide && s.dock_position == crate::settings::DockPosition::Bottom
        });
        let monitor_bottom = cx
            .displays()
            .into_iter()
            .find(|d| {
                let b = d.visible_bounds();
                (f32::from(b.origin.x) - work[0]).abs() < 2.0 && (f32::from(b.origin.y) - work[1]).abs() < 2.0
            })
            .map_or(work[1] + work[3], |d| f32::from(d.bounds().origin.y + d.bounds().size.height));
        let bottom_margin = bottom_clearance(work[1] + work[3], monitor_bottom, dock_floating_bottom);
        let (x, y) = flyout_position(work, WIDTH, HEIGHT, MARGIN, bottom_margin, rtl);
        let origin = point(px(x), px(y));
        let display_id = cx
            .displays()
            .into_iter()
            .find(|d| {
                let b = d.visible_bounds();
                (f32::from(b.origin.x) - work[0]).abs() < 2.0 && (f32::from(b.origin.y) - work[1]).abs() < 2.0
            })
            .map(|d| d.id());

        let backdrop = settings.map_or(BackdropPref::Mica, Settings::backdrop_in_use);
        let dock_plain = settings.is_some_and(|s| s.dock_opaque || s.dock_performance)
            || crate::dock::look::plain()
            || crate::dock::look::popup_no_glass();
        let black = theme::black_popups();
        let glassy = crate::settings::glass_available() && !dock_plain && !black;
        let opaque = black || theme::cleartype_solid() || (dock_plain && backdrop == BackdropPref::Solid);

        let bg = if glassy {
            WindowBackgroundAppearance::Transparent
        } else if opaque {
            WindowBackgroundAppearance::Opaque
        } else {
            match backdrop {
                BackdropPref::Acrylic => WindowBackgroundAppearance::Blurred,
                BackdropPref::MicaAlt => WindowBackgroundAppearance::MicaAltBackdrop,
                BackdropPref::Solid => WindowBackgroundAppearance::Opaque,
                BackdropPref::Mica | BackdropPref::Glass => WindowBackgroundAppearance::MicaBackdrop,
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
            let dark = Palette::for_window(window).dark;
            let hwnd = theme::style_popup(window, cx, dark, false);
            if !glassy && opaque {
                rf_win::window::set_rounded_no_border(hwnd);
                if black {
                    rf_win::window::set_border_color(hwnd, 0x0024_2424);
                }
            }
            if glassy {
                crate::glass::keep_out_of_capture(hwnd);
            }
            let _ = rf_win::window::set_topmost(hwnd, true);
            rf_win::window::bring_to_front(hwnd);
            cx.new(|cx| CastFlyout::new(hwnd, glassy, window, cx))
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
            Err(e) => log::warn!("cast_flyout: window open failed: {e:#}"),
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

    struct CastFlyout {
        hwnd: isize,
        focus: FocusHandle,
        glass: Option<PopupGlass>,
        _glass_watch: Option<Task<()>>,
        discovery: Discovery,
        _scan_task: Task<()>,
        snap: CastSnapshot,
        selected: usize,
        busy_id: Option<(String, bool)>,
        wifi_turning_on: bool,
        note: Option<(String, bool)>,
        scroll: ScrollHandle,
        _subs: Vec<Subscription>,
    }

    impl CastFlyout {
        fn new(hwnd: isize, glassy: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            let dark = Palette::for_window(window).dark;
            let glass = glassy.then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, RIM_CAP));
            let glass_watch = glass.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.glass.as_mut()));
            let act_sub = cx.observe_window_activation(window, |_, window, cx| {
                if !window.is_window_active() {
                    cx.defer(|cx| close(false, cx));
                }
            });

            let (tx, mut rx) = futures::channel::mpsc::unbounded::<CastSnapshot>();
            let discovery = Discovery::start(move |snap| {
                let _ = tx.unbounded_send(snap.clone());
            });
            let scan_task = cx.spawn(async move |this, cx| {
                while let Some(snap) = rx.next().await {
                    let ok = this.update(cx, |v, cx| {
                        v.snap = snap;
                        if v.snap.wifi_on {
                            v.wifi_turning_on = false;
                        }
                        if v.snap.devices.is_empty() {
                            v.selected = 0;
                        } else if v.selected >= v.snap.devices.len() {
                            v.selected = v.snap.devices.len() - 1;
                        }
                        cx.notify();
                    });
                    if ok.is_err() {
                        break;
                    }
                }
            });

            Self {
                hwnd,
                focus,
                glass,
                _glass_watch: glass_watch,
                discovery,
                _scan_task: scan_task,
                snap: CastSnapshot { scanning: true, ..Default::default() },
                selected: 0,
                busy_id: None,
                wifi_turning_on: false,
                note: None,
                scroll: ScrollHandle::new(),
                _subs: vec![act_sub],
            }
        }

        fn refocus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            window.focus(&self.focus, cx);
            self.discovery.rescan();
            cx.notify();
        }

        fn rescan(&mut self, cx: &mut Context<Self>) {
            self.note = None;
            self.discovery.rescan();
            cx.notify();
        }

        fn turn_on_wifi(&mut self, cx: &mut Context<Self>) {
            if self.wifi_turning_on {
                return;
            }
            self.wifi_turning_on = true;
            self.note = None;
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async {
                        rf_win::cast::enable_wifi();
                    })
                    .await;
                cx.background_executor().timer(Duration::from_millis(850)).await;
                let _ = this.update(cx, |v, cx| {
                    v.wifi_turning_on = false;
                    v.discovery.rescan();
                    cx.notify();
                });
            })
            .detach();
        }

        fn toggle_target(&mut self, dev: CastDevice, cx: &mut Context<Self>) {
            if self.busy_id.is_some() {
                return;
            }
            let id = dev.id.clone();
            let connecting = !dev.connected;
            self.busy_id = Some((id.clone(), connecting));
            self.note = None;
            cx.notify();

            cx.spawn(async move |this, cx| {
                let target = dev.clone();
                let outcome = cx.background_executor().spawn(async move { rf_win::cast::toggle_device(&target) }).await;
                let _ = this.update(cx, |v, cx| {
                    if v.busy_id.as_ref().is_some_and(|(cur, _)| *cur == id) {
                        v.busy_id = None;
                    }
                    match outcome {
                        ConnectOutcome::Connected | ConnectOutcome::Disconnected => {
                            v.note = None;
                            v.discovery.rescan();
                        }
                        ConnectOutcome::PairedHandOff => {
                            v.note = Some((t!("Eşleştirildi — akış Windows Yayınla ile başlatılıyor…").to_string(), false));
                            crate::dock::panel_parts::open_uri(WINDOWS_CAST_URI);
                        }
                        ConnectOutcome::NeedsWindowsBroker => {
                            v.note = Some((t!("Akış Windows Yayınla ile başlatılıyor…").to_string(), false));
                            crate::dock::panel_parts::open_uri(WINDOWS_CAST_URI);
                        }
                        ConnectOutcome::Failed => {
                            v.note = Some((t!("Bağlantı kurulamadı").to_string(), true));
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
        }

        fn activate_selected(&mut self, cx: &mut Context<Self>) {
            if let Some(dev) = self.snap.devices.get(self.selected).cloned() {
                self.toggle_target(dev, cx);
            }
        }

        fn on_key_down(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
            let count = self.snap.devices.len();
            match ev.keystroke.key.as_str() {
                "escape" => {
                    cx.defer(|cx| close(true, cx));
                }
                "down" if count > 0 => {
                    self.selected = (self.selected + 1) % count;
                    self.scroll.scroll_to_item(self.selected);
                    cx.notify();
                }
                "up" if count > 0 => {
                    self.selected = if self.selected == 0 { count - 1 } else { self.selected - 1 };
                    self.scroll.scroll_to_item(self.selected);
                    cx.notify();
                }
                "enter" | "space" => {
                    self.activate_selected(cx);
                }
                "r" => {
                    self.rescan(cx);
                }
                _ => {}
            }
        }
    }

    impl Render for CastFlyout {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let dark = p.dark;
            let mut tint = p.window_bg;
            if !crate::settings::materials_available() || theme::cleartype_solid() || theme::black_popups() {
                tint.a = 1.0;
            }
            let surface_bg = match self.glass.as_ref() {
                Some(g) => glass_watch::dock_panel_fill(dark, g.fallback()),
                None => tint,
            };

            let border_col = if dark { hsla(0.0, 0.0, 1.0, 0.14) } else { hsla(0.0, 0.0, 0.0, 0.11) };
            let subtle_fill = if dark { hsla(0.0, 0.0, 1.0, 0.05) } else { hsla(0.0, 0.0, 0.0, 0.04) };
            let hover_bg = if dark { hsla(0.0, 0.0, 1.0, 0.09) } else { hsla(0.0, 0.0, 0.0, 0.065) };
            let selected_bg = Hsla { a: if dark { 0.20 } else { 0.13 }, ..p.accent };
            let selected_border = Hsla { a: if dark { 0.48 } else { 0.38 }, ..p.accent };
            let icon_well = if dark { hsla(0.0, 0.0, 1.0, 0.08) } else { hsla(0.0, 0.0, 0.0, 0.06) };

            let status_line = match self.snap.devices.len() {
                0 => t!("Aygıtlar aranıyor…").to_string(),
                1 => t!("1 aygıt bulundu").to_string(),
                n => t!("{n} aygıt bulundu").replace("{n}", &n.to_string()),
            };

            let show_wifi_banner = self.snap.wifi_available && !self.snap.wifi_on;
            let busy = self.busy_id.clone();

            let device_cards: Vec<_> = self
                .snap
                .devices
                .iter()
                .enumerate()
                .map(|(idx, dev)| {
                    let is_selected = self.selected == idx;
                    let is_busy = busy.as_ref().is_some_and(|(id, _)| *id == dev.id);
                    let busy_connecting = busy.as_ref().is_some_and(|(id, c)| *id == dev.id && *c);

                    let card_bg = if is_selected { selected_bg } else { subtle_fill };
                    let card_border = if is_selected {
                        selected_border
                    } else if dev.connected {
                        Hsla { a: 0.34, ..p.accent }
                    } else {
                        transparent_black()
                    };
                    let well_bg = if dev.connected || is_selected {
                        Hsla { a: 0.22, ..p.accent }
                    } else {
                        icon_well
                    };
                    let well_fg = if dev.connected || is_selected { p.accent } else { p.text };

                    let action_label = if is_busy {
                        if busy_connecting {
                            t!("Bağlanıyor…")
                        } else {
                            t!("Bağlantı kesiliyor…")
                        }
                    } else if dev.connected {
                        t!("Bağlantıyı kes")
                    } else {
                        t!("Bağlan")
                    };

                    let pill_bg = if dev.connected {
                        icon_well
                    } else {
                        Hsla { a: if dark { 0.24 } else { 0.16 }, ..p.accent }
                    };
                    let pill_fg = if dev.connected { p.text } else { p.accent };

                    let dev_click = dev.clone();
                    let sub = device_subtitle(dev);

                    h_flex()
                        .id(("cast-dev", idx))
                        .w_full()
                        .h(px(56.0))
                        .px(px(10.0))
                        .gap(px(10.0))
                        .items_center()
                        .rounded(px(10.0))
                        .border_1()
                        .border_color(card_border)
                        .bg(card_bg)
                        .cursor_pointer()
                        .when(!is_selected, |d| d.hover(move |s| s.bg(hover_bg)))
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.selected != idx {
                                this.selected = idx;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = idx;
                            this.toggle_target(dev_click.clone(), cx);
                        }))
                        .child(
                            div()
                                .w(px(3.0))
                                .h(px(22.0))
                                .rounded(px(2.0))
                                .bg(if is_selected || dev.connected { p.accent } else { transparent_black() }),
                        )
                        .child(
                            div()
                                .size(px(34.0))
                                .flex_shrink_0()
                                .rounded(px(9.0))
                                .bg(well_bg)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(device_icon(dev.kind)).size(px(17.0)).text_color(well_fg)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(px(13.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text)
                                        .truncate()
                                        .child(dev.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(if dev.connected { p.accent } else { p.text_secondary })
                                        .truncate()
                                        .child(sub),
                                ),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .px(px(9.0))
                                .py(px(4.0))
                                .rounded(px(7.0))
                                .bg(pill_bg)
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(pill_fg)
                                .child(action_label),
                        )
                })
                .collect();

            let empty_state = v_flex()
                .w_full()
                .flex_1()
                .items_center()
                .justify_center()
                .px(px(18.0))
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(46.0))
                        .rounded_full()
                        .bg(icon_well)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(L::Cast).size(px(22.0)).text_color(p.accent)),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text)
                        .text_center()
                        .child(t!("Yakında kablosuz ekran bulunamadı")),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .text_center()
                        .child(t!("Ekranınızın veya TV'nizin açık ve kablosuz yayına hazır olduğundan emin olun.")),
                )
                .child(
                    h_flex()
                        .id("cast-empty-rescan")
                        .mt(px(4.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(border_col)
                        .bg(subtle_fill)
                        .gap(px(6.0))
                        .items_center()
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .on_click(cx.listener(|this, _, _, cx| this.rescan(cx)))
                        .child(Icon::new(L::RotateCw).size(px(12.5)).text_color(p.accent))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(t!("Yeniden tara")),
                        ),
                );

            v_flex()
                .id("cast-flyout-root")
                .track_focus(&self.focus)
                .size_full()
                .rounded(theme::RADIUS)
                .border_1()
                .border_color(border_col)
                .bg(surface_bg)
                .overflow_hidden()
                .on_key_down(cx.listener(Self::on_key_down))
                .child(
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
                                        .child(
                                            div()
                                                .size(px(28.0))
                                                .rounded(px(8.0))
                                                .bg(Hsla { a: 0.20, ..p.accent })
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(Icon::new(L::Cast).size(px(15.0)).text_color(p.accent)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(14.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.text)
                                                .child(t!("Yayınla")),
                                        )
                                        .child(
                                            div()
                                                .px(px(6.0))
                                                .py(px(2.0))
                                                .rounded(px(6.0))
                                                .border_1()
                                                .border_color(border_col)
                                                .bg(subtle_fill)
                                                .text_size(px(10.0))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text_secondary)
                                                .child("Win+K"),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(4.0))
                                        .items_center()
                                        .child(
                                            div()
                                                .id("cast-rescan")
                                                .size(px(26.0))
                                                .rounded(px(6.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yenile"), cx))
                                                .on_click(cx.listener(|this, _, _, cx| this.rescan(cx)))
                                                .child(Icon::new(L::RotateCw).size(px(13.0)).text_color(p.text_secondary)),
                                        )
                                        .child(
                                            div()
                                                .id("cast-close")
                                                .size(px(26.0))
                                                .rounded(px(6.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Kapat"), cx))
                                                .on_click(|_, _, cx| cx.defer(|cx| close(true, cx)))
                                                .child(Icon::new(L::X).size(px(13.0)).text_color(p.text_secondary)),
                                        ),
                                ),
                        )
                        // Subtle scanning status line + accent hairline
                        .child(
                            v_flex()
                                .w_full()
                                .gap(px(5.0))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(2.0))
                                        .rounded_full()
                                        .bg(subtle_fill)
                                        .overflow_hidden()
                                        .when(self.snap.scanning, |d| {
                                            d.child(
                                                div()
                                                    .w(relative(0.45))
                                                    .h_full()
                                                    .rounded_full()
                                                    .bg(Hsla { a: 0.75, ..p.accent }),
                                            )
                                        }),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.0))
                                        .text_color(p.text_secondary)
                                        .child(status_line),
                                ),
                        )
                        // Optional Wi-Fi-off banner with 1-click turn-on
                        .when(show_wifi_banner, |d| {
                            d.child(
                                h_flex()
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(8.0))
                                    .gap(px(8.0))
                                    .items_center()
                                    .rounded(px(9.0))
                                    .border_1()
                                    .border_color(border_col)
                                    .bg(subtle_fill)
                                    .child(Icon::new(L::WifiOff).size(px(15.0)).text_color(p.accent))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(11.5))
                                            .text_color(p.text)
                                            .child(t!("Kablosuz ekranları bulmak için Wi-Fi'yi açın")),
                                    )
                                    .child(
                                        div()
                                            .id("cast-enable-wifi")
                                            .flex_shrink_0()
                                            .px(px(9.0))
                                            .py(px(4.0))
                                            .rounded(px(7.0))
                                            .bg(Hsla { a: 0.22, ..p.accent })
                                            .text_size(px(11.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.accent)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(Hsla { a: 0.32, ..p.accent }))
                                            .on_click(cx.listener(|this, _, _, cx| this.turn_on_wifi(cx)))
                                            .child(if self.wifi_turning_on { t!("Bağlanıyor…") } else { t!("Wi-Fi'yi aç") }),
                                    ),
                            )
                        })
                        // Device list or empty state
                        .child(if device_cards.is_empty() {
                            empty_state.into_any_element()
                        } else {
                            div()
                                .id("cast-device-scroll")
                                .flex_1()
                                .min_h_0()
                                .w_full()
                                .overflow_y_scroll()
                                .track_scroll(&self.scroll)
                                .child(v_flex().w_full().gap(px(6.0)).children(device_cards))
                                .into_any_element()
                        })
                        // Optional inline status / error note
                        .when_some(self.note.clone(), |d, (msg, is_err)| {
                            let tone = if is_err { p.danger } else { p.accent };
                            d.child(
                                div()
                                    .w_full()
                                    .px(px(10.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .bg(Hsla { a: 0.16, ..tone })
                                    .text_size(px(11.0))
                                    .text_color(tone)
                                    .truncate()
                                    .child(msg),
                            )
                        })
                        // Footer: Project shortcut, Windows Cast fallback, Display settings
                        .child(
                            h_flex()
                                .w_full()
                                .pt(px(8.0))
                                .border_t_1()
                                .border_color(border_col)
                                .items_center()
                                .justify_between()
                                .gap(px(4.0))
                                .child(
                                    h_flex()
                                        .id("cast-open-project")
                                        .px(px(7.0))
                                        .py(px(4.0))
                                        .rounded(px(6.0))
                                        .gap(px(5.0))
                                        .items_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(hover_bg))
                                        .on_click(|_, _, cx| {
                                            let own_proj = cx.try_global::<Settings>().is_none_or(|s| s.dock_own_project);
                                            cx.defer(move |cx| {
                                                close(false, cx);
                                                if own_proj {
                                                    crate::display_flyout::open(cx);
                                                } else {
                                                    crate::dock::panel_parts::open_uri("DisplaySwitch.exe");
                                                }
                                            });
                                        })
                                        .child(Icon::new(L::Projector).size(px(12.0)).text_color(p.text_secondary))
                                        .child(
                                            div()
                                                .text_size(px(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(p.text)
                                                .child(t!("Yansıt")),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(4.0))
                                        .items_center()
                                        .child(
                                            h_flex()
                                                .id("cast-win-fallback")
                                                .px(px(7.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .gap(px(4.0))
                                                .items_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .on_click(|_, _, cx| {
                                                    crate::dock::panel_parts::open_uri(WINDOWS_CAST_URI);
                                                    cx.defer(|cx| close(false, cx));
                                                })
                                                .child(Icon::new(L::ExternalLink).size(px(11.5)).text_color(p.text_secondary))
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .text_color(p.text_secondary)
                                                        .child(t!("Windows Yayınla")),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .id("cast-display-settings")
                                                .px(px(7.0))
                                                .py(px(4.0))
                                                .rounded(px(6.0))
                                                .gap(px(4.0))
                                                .items_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(hover_bg))
                                                .on_click(|_, _, cx| {
                                                    crate::dock::panel_parts::open_uri("ms-settings:display");
                                                    cx.defer(|cx| close(false, cx));
                                                })
                                                .child(Icon::new(L::Settings2).size(px(11.5)).text_color(p.accent))
                                                .child(
                                                    div()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(p.accent)
                                                        .child(t!("Ekran ayarları")),
                                                ),
                                        ),
                                ),
                        ),
                )
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{MARGIN, bottom_clearance, device_subtitle, flyout_position};
        use rf_win::cast::{CastDevice, CastKind};

        fn sample(kind: CastKind, connected: bool, paired: bool, battery: Option<u8>) -> CastDevice {
            CastDevice {
                id: "dev-1".into(),
                name: "Living Room TV".into(),
                kind,
                connected,
                paired,
                can_pair: true,
                address: None,
                music: false,
                voice: false,
                battery,
            }
        }

        #[test]
        fn cast_flyout_anchors_bottom_right_ltr_and_bottom_left_rtl() {
            let work = [0.0, 0.0, 1920.0, 1032.0];
            assert_eq!(flyout_position(work, 368.0, 420.0, 16.0, 16.0, false), (1536.0, 596.0));
            assert_eq!(flyout_position(work, 368.0, 420.0, 16.0, 16.0, true), (16.0, 596.0));
        }

        #[test]
        fn cast_flyout_clamps_on_small_work_area() {
            let small = [50.0, 40.0, 320.0, 360.0];
            assert_eq!(flyout_position(small, 368.0, 420.0, 16.0, 16.0, false), (66.0, 56.0));
        }

        #[test]
        fn bottom_clearance_adds_dock_room_only_when_work_area_is_unreserved() {
            assert_eq!(bottom_clearance(1080.0, 1080.0, true), 56.0);
            assert_eq!(bottom_clearance(1032.0, 1080.0, true), MARGIN);
            assert_eq!(bottom_clearance(1080.0, 1080.0, false), MARGIN);
        }

        #[test]
        fn device_subtitle_includes_kind_state_and_battery() {
            let audio = sample(CastKind::WirelessAudio, true, true, Some(85));
            let s = device_subtitle(&audio);
            assert!(s.contains("85%"), "{s}");

            let tv = sample(CastKind::NetworkMedia, false, true, None);
            let stv = device_subtitle(&tv);
            assert!(stv.contains("·"), "paired network receiver should carry paired badge: {stv}");
        }
    }
}

#[cfg(windows)]
pub use win::{LAUNCH_ARG, open, shutdown, toggle};

#[cfg(not(windows))]
pub const LAUNCH_ARG: &str = "--cast";
#[cfg(not(windows))]
pub fn open(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn toggle(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn shutdown(_cx: &mut gpui::App) {}
