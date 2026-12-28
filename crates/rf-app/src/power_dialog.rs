//! Native HyperGlass Desktop `Alt+F4` Power Dialog (`rf-app`, Milestone 8).
//!
//! Zero-idle: no window exists while closed. Pressing `Alt+F4` on the Desktop Cover (or running
//! `rustyfiles --power-dialog` / Command Palette) opens a centered HyperGlass card offering
//! Shut down, Restart, Sleep, Hibernate (when available), Sign out, Switch user (when available),
//! and Lock. Remembers the user's last picked action in `Settings::shell_power_last_action`,
//! supports Up/Down cycling, Enter to confirm, and Esc to cancel.

use gpui::*;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::power::{self, Action};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

pub const LAUNCH_ARG: &str = "--power-dialog";

const DIALOG_W: f32 = 448.0;
const DIALOG_H: f32 = 344.0;

struct ActivePowerDialog {
    handle: WindowHandle<PowerDialogView>,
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

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActivePowerDialog>().map(|a| a.handle) else { return };
    cx.remove_global::<ActivePowerDialog>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens (or focuses) the centered HyperGlass Desktop `Alt+F4` Power Dialog.
pub fn open(cx: &mut App) {
    if let Some(handle) = cx.try_global::<ActivePowerDialog>().map(|a| a.handle) {
        if handle
            .update(cx, |v, window, cx| {
                if v.hwnd != 0 {
                    rf_win::window::bring_to_front(v.hwnd);
                }
                window.focus(&v.focus, cx);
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
    let dark = rf_win::accent::system_is_dark();

    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(DIALOG_W), px(DIALOG_H)), cx))),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| PowerDialogView::new(actions, selected, dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActivePowerDialog { handle });
}

struct PowerDialogView {
    hwnd: isize,
    actions: Vec<Action>,
    selected: usize,
    dark: bool,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _sub: Subscription,
}

impl PowerDialogView {
    fn new(actions: Vec<Action>, selected: usize, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            rf_win::window::set_dark_mode(hwnd, dark);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let popup = (hwnd != 0).then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, 1.0));
        let _watch = popup.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        let _sub = cx.observe_window_activation(window, |_, window, cx| {
            if !window.is_window_active() {
                cx.defer(close);
            }
        });
        Self { hwnd, actions, selected, dark, focus, popup, _watch, _sub }
    }

    fn current(&self) -> Action {
        self.actions.get(self.selected).copied().unwrap_or(Action::Shutdown)
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let action = self.current();
        let code = action_to_code(action);
        if cx.has_global::<crate::settings::Settings>() {
            crate::settings::update(cx, move |s| s.power_dialog_last_action = code);
        }
        cx.defer(close);
        std::thread::Builder::new()
            .name("rf-power-act".into())
            .spawn(move || {
                if let Err(e) = power::perform(action) {
                    log::warn!("power_dialog: {action:?} failed: {e}");
                }
            })
            .ok();
    }
}

impl Render for PowerDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };
        let cur = self.current();
        let danger = matches!(cur, Action::Shutdown | Action::Restart);
        let btn_bg = if danger { theme.danger } else { theme.accent };

        v_flex()
            .id("hyperglass-power-dialog")
            .size_full()
            .rounded(px(16.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(18.))
            .gap(px(12.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        cx.defer(close);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.confirm(cx);
                    }
                    "down" | "right" => {
                        cx.stop_propagation();
                        this.selected = step_index(this.selected, 1, this.actions.len());
                        cx.notify();
                    }
                    "up" | "left" => {
                        cx.stop_propagation();
                        this.selected = step_index(this.selected, -1, this.actions.len());
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(
                                div()
                                    .size(px(36.))
                                    .rounded(px(10.))
                                    .bg(with_alpha(btn_bg, 0.20))
                                    .border_1()
                                    .border_color(with_alpha(btn_bg, 0.55))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(action_icon(cur)).size(px(18.)).text_color(btn_bg)),
                            )
                            .child(
                                v_flex()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(t!("Windows'u kapat")))
                                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Bilgisayarın ne yapmasını istiyorsunuz?"))),
                            ),
                    )
                    .child(
                        div()
                            .id("power-dlg-close")
                            .size(px(28.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(wash))
                            .child(Icon::new(L::X).size(px(14.)).text_color(theme.text_secondary))
                            .on_click(|_, _, cx| cx.defer(close)),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .gap(px(4.))
                    .overflow_hidden()
                    .children(self.actions.iter().copied().enumerate().map(|(i, act)| {
                        let sel = i == self.selected;
                        let act_accent = if matches!(act, Action::Shutdown | Action::Restart) { theme.danger } else { theme.accent };
                        h_flex()
                            .id(("power-opt", i))
                            .h(px(34.))
                            .px_3()
                            .gap_2p5()
                            .rounded(px(8.))
                            .border_1()
                            .items_center()
                            .cursor_pointer()
                            .when(sel, |d| d.bg(with_alpha(act_accent, 0.18)).border_color(act_accent))
                            .when(!sel, |d| d.bg(wash).border_color(transparent_black()).hover(|s| s.border_color(border)))
                            .child(Icon::new(action_icon(act)).size(px(14.)).text_color(if sel { act_accent } else { theme.text_secondary }))
                            .child(div().flex_1().text_sm().font_weight(if sel { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).child(action_label(act)))
                            .when(sel, |d| d.child(Icon::new(L::Check).size(px(13.)).text_color(act_accent)))
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                this.selected = i;
                                cx.notify();
                                if ev.click_count() >= 2 {
                                    this.confirm(cx);
                                }
                            }))
                    })),
            )
            .child(div().text_xs().text_color(theme.text_secondary).h(px(28.)).child(action_desc(cur)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("power-dlg-cancel")
                            .px_4()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .text_sm()
                            .cursor_pointer()
                            .child(t!("İptal"))
                            .on_click(|_, _, cx| cx.defer(close)),
                    )
                    .child(
                        div()
                            .id("power-dlg-ok")
                            .px_5()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(btn_bg)
                            .text_color(gpui::white())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(action_label(cur))
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{Action, action_from_code, action_to_code, dialog_actions, step_index};

    #[test]
    fn action_codes_and_order_roundtrip() {
        for a in [Action::Shutdown, Action::Restart, Action::Sleep, Action::Hibernate, Action::SignOut, Action::SwitchUser, Action::Lock] {
            assert_eq!(action_from_code(action_to_code(a)), a);
        }
        let list = dialog_actions(false, false);
        assert_eq!(list.first(), Some(&Action::Shutdown));
        assert!(!list.contains(&Action::Hibernate) && !list.contains(&Action::SwitchUser));
        assert_eq!(step_index(0, -1, list.len()), list.len() - 1);
        assert_eq!(step_index(list.len() - 1, 1, list.len()), 0);
    }
}
