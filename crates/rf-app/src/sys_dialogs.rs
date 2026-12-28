//! Native HyperGlass System Utility Dialogs (`rf-app`, Milestone 8):
//! - **About Windows (`--winver`):** Sleek HyperGlass replacement for `winver.exe` displaying OS
//!   version/build, hardware specs (CPU, GPU, RAM), uptime, Shell mode status, one-click
//!   **"Copy specs"**, and a quick button to open Environment Variables.
//! - **Environment Variables Editor (`--env-vars`):** Dual-tab User (`HKCU`) & System (`HKLM`)
//!   environment editor with search, Add/Edit/Delete, dedicated multi-row visual `PATH` editor
//!   (highlighting missing folders, up/down reorder, add/delete), and `WM_SETTINGCHANGE` broadcast.

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::sys_util::{
    self, EnvEntry, EnvScope, SystemAbout,
};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

pub const WINVER_ARG: &str = "--winver";
pub const ENV_VARS_ARG: &str = "--env-vars";

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

// ============================================================================ About Windows (`winver`)

struct ActiveAbout {
    handle: WindowHandle<AboutWindowsView>,
}
impl Global for ActiveAbout {}

pub fn close_about(cx: &mut App) {
    let Some(h) = cx.try_global::<ActiveAbout>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveAbout>();
    let _ = h.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens the native HyperGlass About Windows (`winver`) card.
pub fn open_about(cx: &mut App) {
    close_about(cx);
    let dark = rf_win::accent::system_is_dark();
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(480.), px(432.)), cx))),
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
        cx.new(|cx| AboutWindowsView::new(dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveAbout { handle });
}

struct AboutWindowsView {
    hwnd: isize,
    info: Option<SystemAbout>,
    copied: bool,
    dark: bool,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
}

impl AboutWindowsView {
    fn new(dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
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

        cx.spawn(async move |this, cx| {
            let info = cx.background_executor().spawn(async { sys_util::read_system_about() }).await;
            let _ = this.update(cx, |me, cx| {
                me.info = Some(info);
                cx.notify();
            });
        })
        .detach();

        Self {
            hwnd,
            info: None,
            copied: false,
            dark,
            focus,
            popup,
            _watch,
        }
    }

    fn copy_specs(&mut self, cx: &mut Context<Self>) {
        let Some(ref info) = self.info else { return };
        let text = sys_util::format_about_summary(info, env!("CARGO_PKG_VERSION"));
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied = true;
        cx.notify();
    }
}

impl Render for AboutWindowsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };

        let spec_row = |lbl: &'static str, val: String| {
            h_flex()
                .justify_between()
                .gap_3()
                .py_1()
                .border_b_1()
                .border_color(with_alpha(border, 0.5))
                .child(div().text_xs().text_color(theme.text_secondary).flex_shrink_0().child(lbl))
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).truncate().text_right().child(val))
        };

        v_flex()
            .id("hyperglass-winver")
            .size_full()
            .rounded(px(16.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(20.))
            .gap(px(12.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if matches!(ev.keystroke.key.as_str(), "escape" | "enter") {
                    cx.stop_propagation();
                    cx.defer(close_about);
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(
                                div()
                                    .size(px(40.))
                                    .rounded(px(10.))
                                    .bg(with_alpha(theme.accent, 0.22))
                                    .border_1()
                                    .border_color(theme.accent)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(Icon::new(L::Monitor).size(px(20.)).text_color(theme.accent)),
                            )
                            .child(
                                v_flex()
                                    .child(
                                        div().text_lg().font_weight(FontWeight::BOLD).child(
                                            self.info
                                                .as_ref()
                                                .map(|i| format!("{} {}", i.os_name, i.display_version))
                                                .unwrap_or_else(|| t!("Windows Hakkında").to_string()),
                                        ),
                                    )
                                    .child(
                                        div().text_xs().text_color(theme.text_secondary).child(
                                            self.info
                                                .as_ref()
                                                .map(|i| format!("OS Build {} · rustyfiles {}", i.build_full, env!("CARGO_PKG_VERSION")))
                                                .unwrap_or_else(|| t!("Yükleniyor…").to_string()),
                                        ),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .id("winver-close")
                            .size(px(28.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(wash))
                            .child(Icon::new(L::X).size(px(14.)).text_color(theme.text_secondary))
                            .on_click(|_, _, cx| cx.defer(close_about)),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .px_3()
                    .py_2()
                    .rounded(px(10.))
                    .bg(wash)
                    .border_1()
                    .border_color(border)
                    .when_some(self.info.clone(), |d, i| {
                        d.child(spec_row(t!("Cihaz"), format!("{} ({})", i.computer_name, i.user_name)))
                            .child(spec_row(t!("İşlemci"), i.cpu))
                            .child(spec_row(t!("Ekran kartı"), i.gpu))
                            .child(spec_row(t!("Bellek"), sys_util::format_ram_gb(i.total_ram_bytes)))
                            .child(spec_row(t!("Çalışma süresi"), sys_util::format_uptime(i.uptime_secs)))
                            .child(spec_row(
                                t!("Kabuk"),
                                if i.shell_active {
                                    "rustyfiles Shell (Explorer-free)".into()
                                } else {
                                    "rustyfiles (Beside Explorer)".into()
                                },
                            ))
                    }),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("winver-open-env")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(wash)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("Ortam değişkenleri…"))
                                    .on_click(|_, _, cx| {
                                        cx.defer(open_env_vars);
                                    }),
                            )
                            .child(
                                div()
                                    .id("winver-copy")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(wash)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(if self.copied { t!("Kopyalandı") } else { t!("Özellikleri kopyala") })
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_specs(cx))),
                            ),
                    )
                    .child(
                        div()
                            .id("winver-ok")
                            .px_5()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(theme.accent)
                            .text_color(gpui::white())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(t!("Tamam"))
                            .on_click(|_, _, cx| cx.defer(close_about)),
                    ),
            )
    }
}

// ============================================================================ Environment Variables Editor

struct ActiveEnvVars {
    handle: WindowHandle<EnvVarsView>,
}
impl Global for ActiveEnvVars {}

pub fn close_env_vars(cx: &mut App) {
    let Some(h) = cx.try_global::<ActiveEnvVars>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveEnvVars>();
    let _ = h.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens the native HyperGlass Environment Variables Editor (`User` & `System` + visual `PATH` editor).
pub fn open_env_vars(cx: &mut App) {
    close_env_vars(cx);
    let dark = rf_win::accent::system_is_dark();
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(690.), px(580.)), cx))),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: true,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| EnvVarsView::new(dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveEnvVars { handle });
}

#[derive(Clone, PartialEq, Eq)]
enum EditMode {
    None,
    Scalar { is_new: bool, orig_name: String, expandable: bool },
    PathList { name: String, expandable: bool, rows: Vec<(String, bool)> },
}

struct EnvVarsView {
    hwnd: isize,
    scope: EnvScope,
    entries: Vec<EnvEntry>,
    loading: bool,
    mode: EditMode,
    status: Option<(bool, String)>,
    search: Entity<InputState>,
    name_input: Entity<InputState>,
    value_input: Entity<InputState>,
    path_add_input: Entity<InputState>,
    focus: FocusHandle,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EnvVarsView {
    fn new(dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            rf_win::window::set_dark_mode(hwnd, dark);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değişken ara…")));
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değişken adı")));
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değer")));
        let path_add_input = cx.new(|cx| InputState::new(window, cx).placeholder(r"C:\Tools\bin"));
        let focus = cx.focus_handle();
        let sub = cx.subscribe_in(&search, window, |_, _, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                cx.notify();
            }
        });
        let popup = (hwnd != 0).then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, 1.0));
        let _watch = popup.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));

        let mut this = Self {
            hwnd,
            scope: EnvScope::User,
            entries: Vec::new(),
            loading: true,
            mode: EditMode::None,
            status: None,
            search,
            name_input,
            value_input,
            path_add_input,
            focus,
            dark,
            popup,
            _watch,
            _subs: vec![sub],
        };
        this.reload(cx);
        this
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let scope = self.scope;
        self.loading = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { sys_util::list_env(scope) }).await;
            let _ = this.update(cx, |me, cx| {
                me.loading = false;
                match res {
                    Ok(list) => me.entries = list,
                    Err(e) => me.status = Some((false, e.to_string())),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn start_edit(&mut self, entry: &EnvEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.status = None;
        if entry.name.eq_ignore_ascii_case("PATH") || entry.value.contains(';') {
            let parts = sys_util::split_path_list(&entry.value);
            let rows = parts.into_iter().map(|p| {
                let exists = sys_util::path_entry_exists(&p);
                (p, exists)
            }).collect();
            self.path_add_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
            self.mode = EditMode::PathList {
                name: entry.name.clone(),
                expandable: entry.expandable,
                rows,
            };
        } else {
            let n = entry.name.clone();
            let v = entry.value.clone();
            self.name_input.update(cx, |s, cx| s.set_value(n, window, cx));
            self.value_input.update(cx, |s, cx| s.set_value(v, window, cx));
            self.mode = EditMode::Scalar {
                is_new: false,
                orig_name: entry.name.clone(),
                expandable: entry.expandable,
            };
        }
        cx.notify();
    }

    fn start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status = None;
        self.name_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.value_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.mode = EditMode::Scalar { is_new: true, orig_name: String::new(), expandable: false };
        self.name_input.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn save_edit(&mut self, cx: &mut Context<Self>) {
        let scope = self.scope;
        let (name, value, expandable, old_name) = match &self.mode {
            EditMode::Scalar { is_new, orig_name, expandable } => {
                let n = self.name_input.read(cx).value().trim().to_string();
                let v = self.value_input.read(cx).value().to_string();
                let old = (!*is_new && !orig_name.eq_ignore_ascii_case(&n)).then(|| orig_name.clone());
                (n, v, *expandable, old)
            }
            EditMode::PathList { name, expandable, rows } => {
                let list: Vec<String> = rows.iter().map(|(s, _)| s.clone()).collect();
                (name.clone(), sys_util::join_path_list(&list), *expandable, None)
            }
            EditMode::None => return,
        };
        if name.is_empty() {
            return;
        }
        self.status = None;
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    if let Some(old) = old_name {
                        let _ = sys_util::delete_env(scope, &old);
                    }
                    sys_util::set_env(scope, &name, &value, expandable)
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                match res {
                    Ok(()) => {
                        me.mode = EditMode::None;
                        me.status = Some((true, t!("Kaydedildi ve sistem bilgilendirildi.").to_string()));
                        me.reload(cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }

    fn delete_var(&mut self, name: String, cx: &mut Context<Self>) {
        let scope = self.scope;
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { sys_util::delete_env(scope, &name) }).await;
            let _ = this.update(cx, |me, cx| {
                match res {
                    Ok(()) => {
                        me.status = Some((true, t!("Silindi.").to_string()));
                        me.reload(cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
    }
}

impl Render for EnvVarsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };
        let q = self.search.read(cx).value().trim().to_ascii_lowercase();
        let filtered: Vec<EnvEntry> = self
            .entries
            .iter()
            .filter(|e| q.is_empty() || e.name.to_ascii_lowercase().contains(&q) || e.value.to_ascii_lowercase().contains(&q))
            .cloned()
            .collect();

        v_flex()
            .id("hyperglass-env-vars")
            .size_full()
            .rounded(px(16.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(16.))
            .gap(px(10.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    if this.mode != EditMode::None {
                        this.mode = EditMode::None;
                        cx.notify();
                    } else {
                        cx.defer(close_env_vars);
                    }
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(L::Terminal).size(px(16.)).text_color(theme.accent))
                            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(t!("Ortam değişkenleri"))),
                    )
                    .child(
                        div()
                            .id("env-close")
                            .size(px(28.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(wash))
                            .child(Icon::new(L::X).size(px(14.)).text_color(theme.text_secondary))
                            .on_click(|_, _, cx| cx.defer(close_env_vars)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_1()
                            .p_1()
                            .rounded(px(9.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .child(
                                div()
                                    .id("env-tab-user")
                                    .px_3()
                                    .py_1()
                                    .rounded(px(7.))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .when(self.scope == EnvScope::User, |d| d.bg(theme.accent).text_color(gpui::white()))
                                    .child(t!("Kullanıcı"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.scope != EnvScope::User {
                                            this.scope = EnvScope::User;
                                            this.mode = EditMode::None;
                                            this.reload(cx);
                                        }
                                    })),
                            )
                            .child(
                                div()
                                    .id("env-tab-system")
                                    .px_3()
                                    .py_1()
                                    .rounded(px(7.))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .when(self.scope == EnvScope::System, |d| d.bg(theme.accent).text_color(gpui::white()))
                                    .child(t!("Sistem"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if this.scope != EnvScope::System {
                                            this.scope = EnvScope::System;
                                            this.mode = EditMode::None;
                                            this.reload(cx);
                                        }
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .h(px(32.))
                            .px_2p5()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .items_center()
                            .child(Icon::new(L::Search).size(px(13.)).text_color(theme.text_secondary))
                            .child(div().flex_1().child(crate::text_menu::input(&self.search).appearance(false))),
                    )
                    .child(
                        div()
                            .id("env-new-btn")
                            .px_3()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(theme.accent)
                            .text_color(gpui::white())
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .child(t!("+ Yeni"))
                            .on_click(cx.listener(|this, _, window, cx| this.start_new(window, cx))),
                    ),
            )
            .when_some(self.status.clone(), |d, (ok, msg)| {
                let col: Hsla = if ok { rgb(0x22C55E).into() } else { theme.danger };
                d.child(div().text_xs().text_color(col).child(msg))
            })
            .child(match self.mode.clone() {
                EditMode::Scalar { .. } => v_flex()
                    .flex_1()
                    .p_3()
                    .gap_3()
                    .rounded(px(10.))
                    .bg(wash)
                    .border_1()
                    .border_color(border)
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Değişken adı")))
                    .child(
                        div()
                            .h(px(34.))
                            .px_2p5()
                            .rounded(px(8.))
                            .bg(with_alpha(gpui::black(), if self.dark { 0.25 } else { 0.05 }))
                            .border_1()
                            .border_color(border)
                            .flex()
                            .items_center()
                            .child(div().w_full().child(crate::text_menu::input(&self.name_input).appearance(false))),
                    )
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Değer")))
                    .child(
                        div()
                            .h(px(34.))
                            .px_2p5()
                            .rounded(px(8.))
                            .bg(with_alpha(gpui::black(), if self.dark { 0.25 } else { 0.05 }))
                            .border_1()
                            .border_color(border)
                            .flex()
                            .items_center()
                            .child(div().w_full().child(crate::text_menu::input(&self.value_input).appearance(false))),
                    )
                    .child(
                        h_flex()
                            .mt_auto()
                            .justify_end()
                            .gap_2()
                            .child(
                                div()
                                    .id("env-edit-cancel")
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(wash)
                                    .border_1()
                                    .border_color(border)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("İptal"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.mode = EditMode::None;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("env-edit-save")
                                    .px_4()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(theme.accent)
                                    .text_color(gpui::white())
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .child(t!("Kaydet"))
                                    .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
                            ),
                    )
                    .into_any_element(),
                EditMode::PathList { name, rows, .. } => v_flex()
                    .flex_1()
                    .p_3()
                    .gap_2()
                    .rounded(px(10.))
                    .bg(wash)
                    .border_1()
                    .border_color(border)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("{name} ({})", rows.len())))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("path-cancel")
                                            .px_3()
                                            .py_1()
                                            .rounded(px(7.))
                                            .bg(wash)
                                            .border_1()
                                            .border_color(border)
                                            .text_xs()
                                            .cursor_pointer()
                                            .child(t!("İptal"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.mode = EditMode::None;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("path-save")
                                            .px_3p5()
                                            .py_1()
                                            .rounded(px(7.))
                                            .bg(theme.accent)
                                            .text_color(gpui::white())
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .cursor_pointer()
                                            .child(t!("Kaydet"))
                                            .on_click(cx.listener(|this, _, _, cx| this.save_edit(cx))),
                                    ),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .flex_1()
                                    .h(px(32.))
                                    .px_2p5()
                                    .rounded(px(7.))
                                    .bg(with_alpha(gpui::black(), if self.dark { 0.25 } else { 0.05 }))
                                    .border_1()
                                    .border_color(border)
                                    .flex()
                                    .items_center()
                                    .child(div().w_full().child(crate::text_menu::input(&self.path_add_input).appearance(false))),
                            )
                            .child(
                                div()
                                    .id("path-add-btn")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(7.))
                                    .bg(with_alpha(theme.accent, 0.22))
                                    .border_1()
                                    .border_color(theme.accent)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .child(t!("Ekle"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let val = this.path_add_input.read(cx).value().trim().to_string();
                                        if !val.is_empty() {
                                            let exists = sys_util::path_entry_exists(&val);
                                            if let EditMode::PathList { rows, .. } = &mut this.mode {
                                                rows.push((val, exists));
                                            }
                                            this.path_add_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
                                            cx.notify();
                                        }
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("path-rows-scroll")
                            .flex_1()
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .children(rows.into_iter().enumerate().map(|(i, (entry, exists))| {
                                h_flex()
                                    .id(("path-item", i))
                                    .h(px(32.))
                                    .px_2p5()
                                    .gap_2()
                                    .rounded(px(7.))
                                    .bg(with_alpha(gpui::black(), if self.dark { 0.20 } else { 0.04 }))
                                    .items_center()
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .size(px(7.))
                                            .rounded_full()
                                            .bg(if exists { rgb(0x22C55E) } else { rgb(0xEF4444) })
                                            .flex_shrink_0(),
                                    )
                                    .child(div().flex_1().min_w_0().text_xs().truncate().child(entry))
                                    .child(
                                        div()
                                            .id(("path-up", i))
                                            .size(px(22.))
                                            .rounded(px(5.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(wash))
                                            .child(Icon::new(L::ArrowUp).size(px(11.)).text_color(theme.text_secondary))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let EditMode::PathList { rows, .. } = &mut this.mode
                                                    && i > 0
                                                {
                                                    rows.swap(i - 1, i);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(("path-down", i))
                                            .size(px(22.))
                                            .rounded(px(5.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(wash))
                                            .child(Icon::new(L::ArrowDown).size(px(11.)).text_color(theme.text_secondary))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let EditMode::PathList { rows, .. } = &mut this.mode
                                                    && i + 1 < rows.len()
                                                {
                                                    rows.swap(i, i + 1);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id(("path-del", i))
                                            .size(px(22.))
                                            .rounded(px(5.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(with_alpha(theme.danger, 0.22)))
                                            .child(Icon::new(L::Trash).size(px(11.)).text_color(theme.danger))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if let EditMode::PathList { rows, .. } = &mut this.mode
                                                    && i < rows.len()
                                                {
                                                    rows.remove(i);
                                                    cx.notify();
                                                }
                                            })),
                                    )
                            })),
                    )
                    .into_any_element(),
                EditMode::None => div()
                    .id("env-vars-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(self.loading, |d| {
                        d.child(div().py_6().text_center().text_xs().text_color(theme.text_secondary).child(t!("Yükleniyor…")))
                    })
                    .children(filtered.into_iter().enumerate().map(|(i, e)| {
                        let e_edit = e.clone();
                        let name_del = e.name.clone();
                        h_flex()
                            .id(("env-row", i))
                            .h(px(36.))
                            .px_3()
                            .gap_3()
                            .rounded(px(8.))
                            .bg(wash)
                            .items_center()
                            .flex_shrink_0()
                            .child(div().w(px(170.)).text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(e.name.clone()))
                            .child(div().flex_1().min_w_0().text_xs().text_color(theme.text_secondary).truncate().child(e.value.clone()))
                            .child(
                                div()
                                    .id(("env-edit-btn", i))
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .bg(with_alpha(theme.accent, 0.16))
                                    .text_xs()
                                    .text_color(theme.accent)
                                    .cursor_pointer()
                                    .child(t!("Düzenle"))
                                    .on_click(cx.listener(move |this, _, window, cx| this.start_edit(&e_edit, window, cx))),
                            )
                            .child(
                                div()
                                    .id(("env-del-btn", i))
                                    .size(px(24.))
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(with_alpha(theme.danger, 0.22)))
                                    .child(Icon::new(L::Trash).size(px(12.)).text_color(theme.danger))
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_var(name_del.clone(), cx))),
                            )
                    }))
                    .into_any_element(),
            })
    }
}
