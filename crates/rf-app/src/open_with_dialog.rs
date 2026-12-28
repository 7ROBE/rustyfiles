//! Native HyperGlass "Open With" App Picker (`rf-app`, Milestone 8).
//!
//! Zero-idle: no window exists while closed. Replaces Windows' legacy `OpenWith.exe` dialog across
//! File Explorer context menus, Desktop Cover, Start Menu, DirectLook, HyperSearch, and CLI
//! (`rustyfiles --open-with <file>`), gated by `Settings::shell_own_open_with` (default `true`).
//! Lists Recommended & Other registered handlers (`rf_win::openwith::picker_apps`) with icons,
//! live search, `Choose an app on your PC…` browse picker, and **`Just once`** / **`Always`** buttons.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::openwith::{self, App as OwApp};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

pub const LAUNCH_ARG: &str = "--open-with";

const WIN_W: f32 = 448.0;
const WIN_H: f32 = 560.0;

struct ActiveOpenWith {
    handle: WindowHandle<OpenWithView>,
}
impl Global for ActiveOpenWith {}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveOpenWith>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveOpenWith>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens the HyperGlass "Open With" picker if `Settings::shell_own_open_with` is enabled,
/// otherwise falls back to Windows' built-in `OpenWith.exe` off the UI thread.
pub fn open_or_windows(path: PathBuf, cx: &mut App) {
    let use_ours = cx
        .try_global::<crate::settings::Settings>()
        .map_or(true, |s| s.shell_own_open_with);
    if use_ours {
        open(path, cx);
    } else {
        std::thread::spawn(move || {
            let _ = rf_win::shell::open_with(&path);
        });
    }
}

/// Background-thread helper (used when no GPUI `&mut App` is in hand): checks `shell_own_open_with`
/// and launches `rustyfiles.exe --open-with <path>` or Windows' `OpenWith.exe`.
pub fn open_or_windows_bg(path: PathBuf) {
    let use_ours = crate::settings::Settings::load_readonly().map_or(true, |s| s.shell_own_open_with);
    if use_ours {
        if let Ok(exe) = std::env::current_exe() {
            if std::process::Command::new(exe).arg(LAUNCH_ARG).arg(&path).spawn().is_ok() {
                return;
            }
        }
    }
    let _ = rf_win::shell::open_with(&path);
}

/// Opens (or replaces) the centered HyperGlass "Open With" window for `path`.
pub fn open(path: PathBuf, cx: &mut App) {
    close(cx);
    let dark = rf_win::accent::system_is_dark();
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(WIN_W), px(WIN_H)), cx))),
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
        cx.new(|cx| OpenWithView::new(path, dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveOpenWith { handle });
}

#[derive(Clone)]
struct PickerRow {
    name: String,
    id: String,
    exe_path: Option<PathBuf>,
    recommended: bool,
    icon: Option<Arc<RenderImage>>,
}

fn shell_icon_to_image(ic: &rf_win::ctxmenu::ShellIcon) -> Option<Arc<RenderImage>> {
    if ic.width == 0 || ic.height == 0 || ic.bgra.len() < (ic.width * ic.height * 4) as usize {
        return None;
    }
    let mut bgra = ic.bgra.clone();
    // GPUI RenderImage expects BGRA pixels in image::RgbaImage container on Windows D3D11.
    let img = image::RgbaImage::from_raw(ic.width, ic.height, std::mem::take(&mut bgra))?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
}

fn to_row(app: OwApp, recommended: bool) -> PickerRow {
    let exe_path = {
        let p = PathBuf::from(&app.id);
        (p.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && p.exists()).then_some(p)
    };
    let icon = app.icon.as_ref().and_then(shell_icon_to_image);
    PickerRow {
        name: app.name,
        id: app.id,
        exe_path,
        recommended,
        icon,
    }
}

/// Pure case-insensitive filter matching app display names or executable filenames.
pub fn filter_indices(names: &[&str], query: &str) -> Vec<usize> {
    let q = query.trim().to_ascii_lowercase();
    names
        .iter()
        .enumerate()
        .filter(|(_, n)| q.is_empty() || n.to_ascii_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect()
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

struct OpenWithView {
    hwnd: isize,
    path: PathBuf,
    ext: String,
    dark: bool,
    loading: bool,
    browsing: bool,
    rows: Vec<PickerRow>,
    selected: Option<usize>,
    error: Option<String>,
    search: Entity<InputState>,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl OpenWithView {
    fn new(path: PathBuf, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            rf_win::window::set_dark_mode(hwnd, dark);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let ext = openwith::ext_for_items(std::slice::from_ref(&path)).unwrap_or_default();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Uygulama ara…")));
        let focus = cx.focus_handle();
        let sub = cx.subscribe_in(&search, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                this.ensure_selection(cx);
                cx.notify();
            }
        });
        let popup = (hwnd != 0).then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, 1.0));
        let _watch = popup.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        search.update(cx, |s, cx| s.focus(window, cx));

        let ext_load = ext.clone();
        cx.spawn_in(window, async move |this, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move {
                    if ext_load.is_empty() {
                        openwith::PickerApps::default()
                    } else {
                        openwith::picker_apps(&ext_load)
                    }
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                let mut list = Vec::new();
                for a in apps.recommended {
                    list.push(to_row(a, true));
                }
                for a in apps.others {
                    list.push(to_row(a, false));
                }
                me.loading = false;
                me.selected = (!list.is_empty()).then_some(0);
                me.rows = list;
                cx.notify();
            });
        })
        .detach();

        Self {
            hwnd,
            path,
            ext,
            dark,
            loading: true,
            browsing: false,
            rows: Vec::new(),
            selected: None,
            error: None,
            search,
            focus,
            popup,
            _watch,
            _subs: vec![sub],
        }
    }

    fn visible_indices(&self, cx: &App) -> Vec<usize> {
        let q = self.search.read(cx).value().to_string();
        let names: Vec<&str> = self.rows.iter().map(|r| r.name.as_str()).collect();
        filter_indices(&names, &q)
    }

    fn ensure_selection(&mut self, cx: &App) {
        let vis = self.visible_indices(cx);
        if self.selected.is_none_or(|s| !vis.contains(&s)) {
            self.selected = vis.first().copied();
        }
    }

    fn browse_exe(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.browsing {
            return;
        }
        self.browsing = true;
        let owner = self.hwnd;
        let title = t!("Bu bilgisayarda uygulama seç").to_string();
        let progs = t!("Programlar").to_string();
        let all = t!("Tüm dosyalar").to_string();
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let picked = cx
                .background_executor()
                .spawn(async move { rf_win::rundlg::browse_file(owner, &title, &progs, &all) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.browsing = false;
                if let Some(exe) = picked {
                    let name = exe.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| exe.display().to_string());
                    let id = exe.to_string_lossy().into_owned();
                    let row = PickerRow {
                        name,
                        id,
                        exe_path: Some(exe),
                        recommended: true,
                        icon: None,
                    };
                    me.rows.insert(0, row);
                    me.selected = Some(0);
                }
                if me.hwnd != 0 {
                    rf_win::window::bring_to_front(me.hwnd);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch(&mut self, always: bool, cx: &mut Context<Self>) {
        let Some(idx) = self.selected else { return };
        let Some(row) = self.rows.get(idx).cloned() else { return };
        let path = self.path.clone();
        let ext = self.ext.clone();
        self.error = None;

        cx.spawn(async move |this, cx| {
            let res: anyhow::Result<()> = cx
                .background_executor()
                .spawn(async move {
                    if always && !ext.is_empty() {
                        let _ = openwith::set_default_for_ext(&ext, &row.id, row.exe_path.as_deref());
                    }
                    if let Some(exe) = row.exe_path.as_deref() {
                        openwith::invoke_exe(exe, &[path])
                    } else if !ext.is_empty() {
                        rf_win::sta::call(std::time::Duration::from_secs(10), move || {
                            openwith::invoke(&ext, &row.id, &[path]).map_err(|e| e.to_string())
                        })
                        .ok_or_else(|| anyhow::anyhow!("Timed out invoking app"))?
                        .map_err(|e| anyhow::anyhow!(e))
                    } else {
                        rf_win::shell::open(&path)
                    }
                })
                .await;
            match res {
                Ok(()) => {
                    let _ = cx.update(close);
                }
                Err(e) => {
                    let _ = this.update(cx, |me, cx| {
                        me.error = Some(e.to_string());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

impl Render for OpenWithView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };

        let fname = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| self.path.display().to_string());
        let vis = self.visible_indices(cx);
        let has_sel = self.selected.is_some();

        v_flex()
            .id("hyperglass-open-with")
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
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        cx.defer(close);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.launch(false, cx);
                    }
                    "down" => {
                        cx.stop_propagation();
                        let vis = this.visible_indices(cx);
                        if !vis.is_empty() {
                            let pos = this.selected.and_then(|s| vis.iter().position(|&v| v == s)).map_or(0, |p| (p + 1) % vis.len());
                            this.selected = Some(vis[pos]);
                            cx.notify();
                        }
                    }
                    "up" => {
                        cx.stop_propagation();
                        let vis = this.visible_indices(cx);
                        if !vis.is_empty() {
                            let pos = this
                                .selected
                                .and_then(|s| vis.iter().position(|&v| v == s))
                                .map_or(vis.len() - 1, |p| (p + vis.len() - 1) % vis.len());
                            this.selected = Some(vis[pos]);
                            cx.notify();
                        }
                    }
                    _ => {}
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(Icon::new(L::AppWindow).size(px(16.)).text_color(theme.accent))
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Birlikte aç")))
                                    .when(!self.ext.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .px_1p5()
                                                .py_0p5()
                                                .rounded(px(5.))
                                                .bg(with_alpha(theme.accent, 0.20))
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(theme.accent)
                                                .child(self.ext.clone()),
                                        )
                                    }),
                            )
                            .child(div().text_xs().text_color(theme.text_secondary).truncate().child(fname)),
                    )
                    .child(
                        div()
                            .id("open-with-close")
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
                h_flex()
                    .h(px(34.))
                    .px_2p5()
                    .gap_2()
                    .rounded(px(8.))
                    .bg(wash)
                    .border_1()
                    .border_color(border)
                    .items_center()
                    .child(Icon::new(L::Search).size(px(14.)).text_color(theme.text_secondary))
                    .child(div().flex_1().child(crate::text_menu::input(&self.search).appearance(false))),
            )
            .child(
                div()
                    .id("open-with-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(self.loading, |d| {
                        d.child(div().py_6().text_center().text_xs().text_color(theme.text_secondary).child(t!("Yükleniyor…")))
                    })
                    .when(!self.loading && vis.is_empty(), |d| {
                        d.child(div().py_6().text_center().text_xs().text_color(theme.text_secondary).child(t!("Eşleşen uygulama bulunamadı")))
                    })
                    .children(vis.into_iter().map(|idx| {
                        let row = &self.rows[idx];
                        let sel = self.selected == Some(idx);
                        let icon_el: AnyElement = match row.icon.clone() {
                            Some(img) => gpui::img(img).size(px(20.)).flex_shrink_0().into_any_element(),
                            None => Icon::new(L::AppWindow).size(px(18.)).text_color(theme.text_secondary).into_any_element(),
                        };
                        h_flex()
                            .id(("open-with-row", idx))
                            .h(px(40.))
                            .px_2p5()
                            .gap_2p5()
                            .rounded(px(8.))
                            .border_1()
                            .items_center()
                            .cursor_pointer()
                            .flex_shrink_0()
                            .when(sel, |d| d.bg(with_alpha(theme.accent, 0.20)).border_color(theme.accent))
                            .when(!sel, |d| d.bg(wash).border_color(transparent_black()).hover(|s| s.border_color(border)))
                            .child(icon_el)
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(row.name.clone()))
                                    .when(row.recommended, |d| {
                                        d.child(div().text_size(px(10.)).text_color(theme.text_secondary).child(t!("Önerilen")))
                                    }),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                this.selected = Some(idx);
                                cx.notify();
                                if ev.click_count() >= 2 {
                                    this.launch(false, cx);
                                }
                            }))
                    })),
            )
            .when_some(self.error.clone(), |d, err| {
                d.child(div().text_xs().text_color(theme.danger).child(err))
            })
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .pt_1()
                    .child(
                        h_flex()
                            .id("open-with-browse")
                            .px_2p5()
                            .py_1p5()
                            .gap_1p5()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .text_xs()
                            .cursor_pointer()
                            .child(Icon::new(L::FolderOpen).size(px(13.)).text_color(theme.text_secondary))
                            .child(t!("Bilgisayardan seç…"))
                            .on_click(cx.listener(|this, _, window, cx| this.browse_exe(window, cx))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("open-with-once")
                                    .px_3p5()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(wash)
                                    .border_1()
                                    .border_color(border)
                                    .text_sm()
                                    .when(has_sel, |d| d.cursor_pointer())
                                    .when(!has_sel, |d| d.opacity(0.45))
                                    .child(t!("Yalnızca bir kez"))
                                    .on_click(cx.listener(|this, _, _, cx| this.launch(false, cx))),
                            )
                            .child(
                                div()
                                    .id("open-with-always")
                                    .px_4()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(theme.accent)
                                    .text_color(gpui::white())
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(has_sel, |d| d.cursor_pointer())
                                    .when(!has_sel, |d| d.opacity(0.45))
                                    .child(t!("Her zaman"))
                                    .on_click(cx.listener(|this, _, _, cx| this.launch(true, cx))),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::filter_indices;

    #[test]
    fn filters_app_names_case_insensitively() {
        let names = ["Notepad", "Visual Studio Code", "Paint"];
        assert_eq!(filter_indices(&names, ""), vec![0, 1, 2]);
        assert_eq!(filter_indices(&names, "code"), vec![1]);
        assert_eq!(filter_indices(&names, "PAI"), vec![2]);
    }
}
