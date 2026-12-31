//! Native HyperGlass Desktop `Alt+F4` Power Dialog (`rf-app`, Milestone 8).
//!
//! Zero-idle: no window exists while closed. Pressing `Alt+F4` on the Desktop Cover (or running
//! `rustyfiles --power-dialog`) opens a centered, natively draggable HyperGlass window offering
//! Shut down, Restart, Sleep, Hibernate (when available), Sign out, Switch user (when available),
//! and Lock. Dynamically sized to fit every action with zero clipping, remembers the user's last
//! picked action in `Settings::power_dialog_last_action`, respects custom RustyFiles themes &
//! live `WindowGlass`, and supports Up/Down cycling, Enter to confirm, and Esc to cancel.

use gpui::*;
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::power::{self, Action};

use crate::t;
use crate::theme::{self, Palette};

pub const LAUNCH_ARG: &str = "--power-dialog";

const DIALOG_W: f32 = 444.0;

struct ActivePowerDialog {
    window: AnyWindowHandle,
}
impl Global for ActivePowerDialog {}

/// Maps a persisted numeric index to a `power::Action`. Pure.
pub fn action_from_code(code: u8) -> Action {
    match code {
        0 => Action::Shutdown,
        1 => Action::Restart,
        2 => Action::Sleep,
        3 => Action::Hibernate,
        4 => Action::SignOut,
        5 => Action::SwitchUser,
        6 => Action::Lock,
        _ => Action::Shutdown,
    }
}

/// Maps a `power::Action` to a stable numeric code persisted in Settings. Pure.
pub fn action_to_code(action: Action) -> u8 {
    match action {
        Action::Shutdown => 0,
        Action::Restart => 1,
        Action::Sleep => 2,
        Action::Hibernate => 3,
        Action::SignOut => 4,
        Action::SwitchUser => 5,
        Action::Lock => 6,
    }
}

/// Preferred display order for the Desktop `Alt+F4` dialog (Shut down first, like Windows). Pure.
pub fn dialog_actions(hibernate: bool, switch_user: bool) -> Vec<Action> {
    let mut out = vec![Action::Shutdown, Action::Restart, Action::Sleep];
    if hibernate {
        out.push(Action::Hibernate);
    }
    out.push(Action::SignOut);
    if switch_user {
        out.push(Action::SwitchUser);
    }
    out.push(Action::Lock);
    out
}

/// Exact window height for `count` power rows (zero clipping for 5–7 actions). Pure.
pub fn dialog_height(count: usize) -> f32 {
    // Title bar (36) + intro header (58) + rows (count * 40 + (count - 1) * 6) + description (36) + footer (56) + outer pad (32)
    let rows = (count as f32) * 40.0 + (count.saturating_sub(1) as f32) * 6.0;
    (226.0 + rows).max(360.0)
}

/// Steps the selected index cleanly with wrap-around. Pure.
pub fn step_index(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (current as isize + delta).rem_euclid(len as isize) as usize
}

fn action_label(a: Action) -> &'static str {
    match a {
        Action::Shutdown => t!("Bilgisayarı kapat"),
        Action::Restart => t!("Yeniden başlat"),
        Action::Sleep => t!("Uyku"),
        Action::Hibernate => t!("Hazırda beklet"),
        Action::SignOut => t!("Oturumu kapat"),
        Action::SwitchUser => t!("Kullanıcı değiştir"),
        Action::Lock => t!("Kilitle"),
    }
}

fn action_desc(a: Action) -> &'static str {
    match a {
        Action::Shutdown => t!("Tüm uygulamaları kapatır ve bilgisayarı tamamen kapatır."),
        Action::Restart => t!("Tüm uygulamaları kapatır, bilgisayarı kapatır ve yeniden açar."),
        Action::Sleep => t!("Bilgisayar düşük güçte açık kalır; uygulamalarınız hazır bekler."),
        Action::Hibernate => t!("Oturumu diske kaydeder ve bilgisayarı kapatır; açılınca kaldığınız yerden devam eder."),
        Action::SignOut => t!("Tüm uygulamaları kapatır ve Windows oturumunuzu kapatır."),
        Action::SwitchUser => t!("Uygulamalarınız açık kalırken başka bir kullanıcı hesabına geçer."),
        Action::Lock => t!("Ekranı hemen kilitler; açık uygulamalarınız çalışmaya devam eder."),
    }
}

fn action_icon(a: Action) -> L {
    match a {
        Action::Shutdown => L::Power,
        Action::Restart => L::RotateCw,
        Action::Sleep => L::Moon,
        Action::Hibernate => L::HardDrive,
        Action::SignOut => L::LogOut,
        Action::SwitchUser => L::Users,
        Action::Lock => L::Lock,
    }
}

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

pub fn close(cx: &mut App) {
    let Some(win) = cx.try_global::<ActivePowerDialog>().map(|a| a.window) else { return };
    cx.remove_global::<ActivePowerDialog>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens (or focuses) the centered, natively draggable HyperGlass Desktop `Alt+F4` Power Dialog.
pub fn open(cx: &mut App) {
    if let Some(win) = cx.try_global::<ActivePowerDialog>().map(|a| a.window) {
        if win
            .update(cx, |_, window, _| {
                let h = crate::look::window::hwnd_of(window);
                if h != 0 {
                    rf_win::window::bring_to_front(h);
                }
                window.activate_window();
            })
            .is_ok()
        {
            return;
        }
        cx.remove_global::<ActivePowerDialog>();
    }

    let last_code = cx
        .try_global::<crate::settings::Settings>()
        .map_or(0, |s| s.power_dialog_last_action);
    let actions = dialog_actions(power::hibernate_offered(), power::switch_user_offered());
    let preferred = action_from_code(last_code);
    let selected = actions.iter().position(|&a| a == preferred).unwrap_or(0);
    let h = dialog_height(actions.len());

    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(DIALOG_W), px(h)), cx))),
        display_id: display,
        is_resizable: false,
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };

    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| PowerDialogView::new(actions, selected, window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActivePowerDialog { window: win });
        }
        Err(e) => log::warn!("power dialog: could not open window: {e:#}"),
    }
}

struct PowerDialogView {
    actions: Vec<Action>,
    selected: usize,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
}

impl PowerDialogView {
    fn new(actions: Vec<Action>, selected: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActivePowerDialog>() {
                cx.remove_global::<ActivePowerDialog>();
            }
            true
        });
        window.focus(&focus, cx);
        window.activate_window();
        Self {
            actions,
            selected,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
        }
    }

    fn confirm(&self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(&act) = self.actions.get(self.selected) else { return };
        let code = action_to_code(act);
        crate::settings::update(cx, move |s| {
            s.power_dialog_last_action = code;
        });
        if cx.has_global::<ActivePowerDialog>() {
            cx.remove_global::<ActivePowerDialog>();
        }
        window.remove_window();
        std::thread::spawn(move || {
            if let Err(e) = power::perform(act) {
                log::warn!("power dialog: {act:?} failed: {e:#}");
            }
        });
    }
}

impl Render for PowerDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        let hwnd = crate::look::window::hwnd_of(window);
        if crate::glass::shown(hwnd) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            if hwnd != 0 {
                rf_win::window::set_dark_mode(hwnd, p.dark);
            }
        }
        let acrylic = crate::theme::properties_acrylic();
        if self.acrylic_seen != acrylic {
            self.acrylic_seen = acrylic;
            window.set_background_appearance(crate::theme::properties_material());
        }
        self.glass.sync(
            crate::theme::window_glass(),
            p.dark,
            crate::theme::properties_material(),
            window,
            cx,
            |v: &mut PowerDialogView| &mut v.glass,
        );
        let title = t!("Windows'u Kapat");
        window.set_window_title(title);

        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let active_action = self.actions.get(self.selected).copied().unwrap_or(Action::Shutdown);
        let danger: Hsla = rgb(0xDC2626).into();
        let is_danger = matches!(active_action, Action::Shutdown | Action::Restart);

        v_flex()
            .id("hyperglass-power-dialog")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        window.remove_window();
                    }
                    "up" => {
                        cx.stop_propagation();
                        this.selected = step_index(this.selected, -1, this.actions.len());
                        cx.notify();
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.selected = step_index(this.selected, 1, this.actions.len());
                        cx.notify();
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.confirm(window, cx);
                    }
                    _ => {}
                }
            }))
            .child(
                p.title_bar(
                    theme::TITLEBAR_H,
                    typography::CAPTION.apply(
                        h_flex()
                            .w(bar_w)
                            .min_w_0()
                            .overflow_hidden()
                            .gap(space::SM)
                            .child(Icon::new(L::Power).size(icon::SM).text_color(if is_danger { danger } else { p.accent }))
                            .child(div().flex_1().min_w_0().truncate().child(title)),
                    ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .px_4()
                    .pt_2()
                    .pb_3()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .size(px(38.))
                                    .rounded(theme::RADIUS)
                                    .bg(if is_danger { danger.opacity(0.18) } else { p.accent.opacity(0.18) })
                                    .border_1()
                                    .border_color(if is_danger { danger.opacity(0.6) } else { p.accent.opacity(0.6) })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(action_icon(active_action)).size(px(19.)).text_color(if is_danger { danger } else { p.accent })),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(title))
                                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Bilgisayarın ne yapmasını istiyorsunuz?"))),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .children(self.actions.iter().enumerate().map(|(i, &act)| {
                                let picked = i == self.selected;
                                let row_danger = matches!(act, Action::Shutdown | Action::Restart);
                                let accent_c = if row_danger { danger } else { p.accent };
                                h_flex()
                                    .id(("power-row", i))
                                    .h(px(40.))
                                    .px_3()
                                    .gap_2p5()
                                    .rounded(theme::RADIUS_SM)
                                    .border_1()
                                    .items_center()
                                    .cursor_pointer()
                                    .when(picked, |d| d.bg(accent_c.opacity(0.20)).border_color(accent_c))
                                    .when(!picked, |d| d.bg(p.card_bg).border_color(p.border).hover(|s| s.bg(p.hover)))
                                    .child(Icon::new(action_icon(act)).size(px(15.)).text_color(if picked { accent_c } else { p.text_secondary }))
                                    .child(div().flex_1().text_sm().font_weight(if picked { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).child(action_label(act)))
                                    .when(picked, |d| d.child(Icon::new(L::Check).size(px(14.)).text_color(accent_c)))
                                    .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                        this.selected = i;
                                        if ev.click_count() >= 2 {
                                            this.confirm(window, cx);
                                        } else {
                                            cx.notify();
                                        }
                                    }))
                            })),
                    )
                    .child(
                        div()
                            .min_h(px(30.))
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(action_desc(active_action)),
                    ),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .justify_end()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        div()
                            .id("power-cancel")
                            .min_w(px(84.))
                            .h(px(32.))
                            .px_3()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.dialog_button_hover()))
                            .active(|s| s.bg(p.dialog_button_pressed()))
                            .child(t!("İptal"))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        div()
                            .id("power-confirm")
                            .min_w(px(108.))
                            .h(px(32.))
                            .px_4()
                            .rounded(theme::RADIUS_SM)
                            .bg(if is_danger { danger } else { p.accent })
                            .text_color(if is_danger { gpui::white() } else { p.accent_text })
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .when(!is_danger, |d| d.hover(|s| p.dialog_primary_hover(s)))
                            .when(is_danger, |d| d.hover(move |s| s.bg(danger.opacity(0.88))))
                            .child(action_label(active_action))
                            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, action_from_code, action_to_code, dialog_actions, dialog_height, step_index};

    #[test]
    fn power_dialog_codes_actions_and_height_fit_cleanly() {
        for code in 0..=6u8 {
            assert_eq!(action_to_code(action_from_code(code)), code);
        }
        let full = dialog_actions(true, true);
        assert_eq!(full.first(), Some(&Action::Shutdown));
        assert_eq!(full.len(), 7);
        assert!(dialog_height(7) > dialog_height(6));
        assert!(dialog_height(6) >= 440.0);
        assert_eq!(step_index(0, -1, 7), 6);
        assert_eq!(step_index(6, 1, 7), 0);
    }
}
