//! Native HyperGlass "Open With" App Picker (`rf-app`, Milestone 8).
//!
//! Replaces Windows' legacy `OpenWith.exe` dialog with a fast, natively draggable, live HyperGlass
//! window (`--open-with <path>`) showing recommended apps, other registered apps, instant search,
//! "Choose an app on your PC…" `.exe` browse, and **"Just once"** vs **"Always"** association
//! (`rf_win::openwith`). Toggleable via `Settings::shell_own_open_with`.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::openwith::{self, App as OwApp};

use crate::t;
use crate::theme::{self, Palette};

pub const LAUNCH_ARG: &str = "--open-with";

const WIN_W: f32 = 480.0;
const WIN_H: f32 = 544.0;
const MIN_W: f32 = 400.0;
const MIN_H: f32 = 420.0;

struct ActiveOpenWith {
    window: AnyWindowHandle,
}
impl Global for ActiveOpenWith {}

pub fn close(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveOpenWith>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveOpenWith>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens either RustyFiles' HyperGlass "Open With" picker or Windows' built-in `OpenWith.exe`,
/// depending on `Settings::shell_own_open_with`.
pub fn open_or_windows(path: PathBuf, cx: &mut App) {
    let own = cx
        .try_global::<crate::settings::Settings>()
        .is_none_or(|s| s.shell_own_open_with);
    if own {
        open(path, cx);
    } else {
        cx.background_executor()
            .spawn(async move {
                let _ = rf_win::shell::open_with(&path);
            })
            .detach();
    }
}

/// Non-GPUI helper for background threads (e.g., DirectLook / shell menus): launches
/// `rustyfiles.exe --open-with <path>` when enabled, otherwise calls Windows' `OpenWith.exe`.
pub fn open_or_windows_bg(path: PathBuf) {
    use crate::settings::SettingsExt as _;
    let own = crate::settings::Settings::load().shell_own_open_with;
    if own {
        if let Ok(exe) = std::env::current_exe() {
            if std::process::Command::new(exe)
                .arg(LAUNCH_ARG)
                .arg(&path)
                .spawn()
                .is_ok()
            {
                return;
            }
        }
    }
    let _ = rf_win::shell::open_with(&path);
}

/// Opens (or replaces) the centered, natively draggable HyperGlass "Open With" window for `path`.
pub fn open(path: PathBuf, cx: &mut App) {
    close(cx);
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(WIN_W), px(WIN_H)), cx))),
        display_id: display,
        window_min_size: Some(size(px(MIN_W), px(MIN_H))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| OpenWithView::new(path, window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveOpenWith { window: win });
        }
        Err(e) => log::warn!("open with dialog: could not open window: {e:#}"),
    }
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

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

struct OpenWithView {
    path: PathBuf,
    ext: String,
    loading: bool,
    browsing: bool,
    rows: Vec<PickerRow>,
    selected: Option<usize>,
    error: Option<String>,
    search: Entity<InputState>,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _subs: Vec<Subscription>,
}

impl OpenWithView {
    fn new(path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let ext = openwith::ext_for_items(std::slice::from_ref(&path)).unwrap_or_default();
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Uygulama ara…")));
        let focus = cx.focus_handle();
        let sub = cx.subscribe_in(&search, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                this.ensure_selection(cx);
                cx.notify();
            }
        });
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveOpenWith>() {
                cx.remove_global::<ActiveOpenWith>();
            }
            true
        });
        search.update(cx, |s, cx| s.focus(window, cx));
        window.activate_window();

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
            path,
            ext,
            loading: true,
            browsing: false,
            rows: Vec::new(),
            selected: None,
            error: None,
            search,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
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
        let owner = crate::look::window::hwnd_of(window);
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
                if let Some(exe_path) = picked {
                    let id = exe_path.to_string_lossy().into_owned();
                    let name = exe_path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| id.clone());
                    if let Some(pos) = me.rows.iter().position(|r| r.id.eq_ignore_ascii_case(&id)) {
                        me.selected = Some(pos);
                    } else {
                        me.rows.insert(
                            0,
                            PickerRow {
                                name,
                                id,
                                exe_path: Some(exe_path),
                                recommended: true,
                                icon: None,
                            },
                        );
                        me.selected = Some(0);
                    }
                    me.error = None;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn launch_selected(&mut self, always: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(idx) = self.selected else { return };
        let Some(row) = self.rows.get(idx).cloned() else { return };
        let file = self.path.clone();
        let ext = self.ext.clone();
        let ext_for_default = ext.clone();
        let row_id = row.id.clone();
        let row_name = row.name.clone();
        let exe_path = row.exe_path.clone();

        if cx.has_global::<ActiveOpenWith>() {
            cx.remove_global::<ActiveOpenWith>();
        }
        window.remove_window();

        cx.background_executor()
            .spawn(async move {
                if always && !ext_for_default.is_empty() {
                    if let Err(e) = openwith::set_default_for_ext(
                        &ext_for_default,
                        &row_id,
                        exe_path.as_deref(),
                    ) {
                        log::warn!("openwith: set_default_for_ext failed: {e:#}");
                    }
                }
                let res = if let Some(ref exe) = exe_path {
                    openwith::invoke_exe(exe, std::slice::from_ref(&file))
                } else if !ext.is_empty() {
                    openwith::invoke(&ext, &row_id, std::slice::from_ref(&file))
                } else {
                    rf_win::shell::open_with(&file)
                };
                if let Err(e) = res {
                    log::warn!("openwith: launch failed for {}: {e:#}", row_name);
                }
            })
            .detach();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let vis = self.visible_indices(cx);
        if vis.is_empty() {
            self.selected = None;
            return;
        }
        let cur_pos = self.selected.and_then(|s| vis.iter().position(|&v| v == s)).unwrap_or(0);
        let next_pos = (cur_pos as isize + delta).rem_euclid(vis.len() as isize) as usize;
        self.selected = Some(vis[next_pos]);
        cx.notify();
    }
}

impl Render for OpenWithView {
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
            |v: &mut OpenWithView| &mut v.glass,
        );
        let title = t!("Birlikte aç");
        window.set_window_title(title);

        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let file_name = self
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.to_string_lossy().into_owned());
        let subtitle = if self.ext.is_empty() {
            file_name
        } else {
            format!("{file_name} · {}", self.ext.to_ascii_uppercase())
        };

        let vis = self.visible_indices(cx);
        let can_always = !self.ext.is_empty() && self.selected.is_some();
        let can_once = self.selected.is_some();

        let rec_indices: Vec<usize> = vis.iter().copied().filter(|&i| self.rows[i].recommended).collect();
        let other_indices: Vec<usize> = vis.iter().copied().filter(|&i| !self.rows[i].recommended).collect();

        let render_row = |i: usize, row: &PickerRow, picked: bool, cx: &mut Context<Self>| {
            let icon_el: AnyElement = match &row.icon {
                Some(img) => gpui::img(img.clone()).size(px(22.)).flex_shrink_0().into_any_element(),
                None => div()
                    .size(px(22.))
                    .rounded(px(5.))
                    .bg(p.accent.opacity(0.18))
                    .flex()
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(Icon::new(L::AppWindow).size(px(13.)).text_color(p.accent))
                    .into_any_element(),
            };
            h_flex()
                .id(("ow-app", i))
                .h(px(40.))
                .px_2p5()
                .gap_2p5()
                .rounded(theme::RADIUS_SM)
                .border_1()
                .items_center()
                .cursor_pointer()
                .when(picked, |d| d.bg(p.accent.opacity(0.20)).border_color(p.accent))
                .when(!picked, |d| d.border_color(transparent_black()).hover(|s| s.bg(p.hover).border_color(p.border)))
                .child(icon_el)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .font_weight(if picked { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                        .truncate()
                        .child(row.name.clone()),
                )
                .when(picked, |d| d.child(Icon::new(L::Check).size(px(14.)).text_color(p.accent)))
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    this.selected = Some(i);
                    if ev.click_count() >= 2 {
                        this.launch_selected(false, window, cx);
                    } else {
                        cx.notify();
                    }
                }))
        };

        let mut list = v_flex().gap(px(3.)).p_1p5();
        if self.loading {
            list = list.child(
                div()
                    .py_8()
                    .text_center()
                    .text_sm()
                    .text_color(p.text_secondary)
                    .child(t!("Uygulamalar yükleniyor…")),
            );
        } else if vis.is_empty() {
            list = list.child(
                div()
                    .py_8()
                    .text_center()
                    .text_sm()
                    .text_color(p.text_secondary)
                    .child(t!("Eşleşen uygulama bulunamadı.")),
            );
        } else {
            if !rec_indices.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .pt_1()
                        .pb_0p5()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(t!("Önerilen uygulamalar")),
                );
                for idx in rec_indices {
                    list = list.child(render_row(idx, &self.rows[idx], self.selected == Some(idx), cx));
                }
            }
            if !other_indices.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .pt_2()
                        .pb_0p5()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(t!("Diğer uygulamalar")),
                );
                for idx in other_indices {
                    list = list.child(render_row(idx, &self.rows[idx], self.selected == Some(idx), cx));
                }
            }
        }

        v_flex()
            .id("hyperglass-open-with")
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
                        this.move_selection(-1, cx);
                    }
                    "down" => {
                        cx.stop_propagation();
                        this.move_selection(1, cx);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.launch_selected(false, window, cx);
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
                            .child(Icon::new(L::AppWindow).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(format!("{title} — {subtitle}"))),
                    ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pt_2()
                    .pb_3()
                    .gap_2p5()
                    .child(crate::text_menu::input(&self.search))
                    .child(
                        div()
                            .id("ow-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .rounded(theme::RADIUS)
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(p.border)
                            .child(list),
                    )
                    .when_some(self.error.clone(), |d, err| {
                        d.child(div().text_xs().text_color(rgb(0xEF4444)).child(err))
                    }),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        div()
                            .id("ow-browse")
                            .h(px(32.))
                            .px_3()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.dialog_button_hover()))
                            .child(Icon::new(L::FolderOpen).size(px(13.)).text_color(p.text_secondary))
                            .child(t!("Bilgisayardan seç…"))
                            .on_click(cx.listener(|this, _, window, cx| this.browse_exe(window, cx))),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("ow-once")
                                    .h(px(32.))
                                    .px_3()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.hover)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .when(!can_once, |d| d.opacity(0.45))
                                    .when(can_once, |d| {
                                        d.cursor_pointer()
                                            .hover(|s| s.bg(p.dialog_button_hover()))
                                            .on_click(cx.listener(|this, _, window, cx| this.launch_selected(false, window, cx)))
                                    })
                                    .child(t!("Yalnızca bir kez")),
                            )
                            .child(
                                div()
                                    .id("ow-always")
                                    .h(px(32.))
                                    .px_4()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.accent)
                                    .text_color(p.accent_text)
                                    .flex()
                                    .items_center()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .when(!can_always, |d| d.opacity(0.45))
                                    .when(can_always, |d| {
                                        d.cursor_pointer()
                                            .hover(|s| p.dialog_primary_hover(s))
                                            .on_click(cx.listener(|this, _, window, cx| this.launch_selected(true, window, cx)))
                                    })
                                    .child(t!("Her zaman")),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::filter_indices;

    #[test]
    fn filter_indices_matches_case_insensitively() {
        let names = ["Notepad", "Visual Studio Code", "RustyFiles"];
        assert_eq!(filter_indices(&names, ""), vec![0, 1, 2]);
        assert_eq!(filter_indices(&names, "code"), vec![1]);
        assert_eq!(filter_indices(&names, "NOTE"), vec![0]);
        assert!(filter_indices(&names, "zzz").is_empty());
    }
}
