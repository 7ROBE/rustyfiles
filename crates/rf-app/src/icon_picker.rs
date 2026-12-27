//! Native HyperGlass `.dll` / `.exe` / `.ico` Icon Picker window for Properties (Shortcut, Web
//! Shortcut, and Folder Customize tabs), replacing Windows' legacy `PickIconDlg`.
//!
//! Strictly zero-idle: opened only when the user clicks "Change icon…", loads icons in small
//! background-extracted pages (`rf_win::icon_extract`), retires GPU atlas textures on page switch
//! and teardown, and respects HyperGlass + custom app themes (`Palette::for_window`).

use std::path::Path;
use std::sync::Arc;

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::icon_extract::{PRESETS, extract_range, icon_count};

use crate::image_cache::to_render_image;
use crate::t;
use crate::theme::{self, Palette};

/// Number of icons extracted and shown per page (keeps load latency <30 ms and GPU memory tiny).
const PAGE_SIZE: usize = 72;
const EXTRACT_PX: u32 = 32;
const DEFAULT_SIZE: [f32; 2] = [560., 520.];
const MIN_SIZE: [f32; 2] = [440., 400.];

/// Total number of pages for `total` icons (always at least 1). Pure.
pub(crate) fn page_count(total: usize) -> usize {
    total.div_ceil(PAGE_SIZE).max(1)
}

/// Page index containing `index` within `total` icons. Negative indices (Win32 resource IDs) or
/// out-of-range indices clamp to page 0 or the last page. Pure.
pub(crate) fn page_for_index(index: i32, total: usize) -> usize {
    if total == 0 || index <= 0 {
        return 0;
    }
    let idx = (index as usize).min(total - 1);
    idx / PAGE_SIZE
}

/// `(start, count)` slice for `page` within `total` icons. Pure.
pub(crate) fn page_range(page: usize, total: usize) -> (usize, usize) {
    let start = page.saturating_mul(PAGE_SIZE);
    if start >= total {
        return (0, 0);
    }
    (start, (total - start).min(PAGE_SIZE))
}

/// Opens the native HyperGlass Icon Picker window starting at `(start_file, start_index)` and
/// invokes `on_pick(file, index, cx)` if the user confirms a choice.
pub fn open(
    start_file: String,
    start_index: i32,
    on_pick: impl FnOnce(String, i32, &mut App) + 'static,
    cx: &mut App,
) {
    let file = if start_file.trim().is_empty() { PRESETS[0].1.to_string() } else { start_file };
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            display,
            size(px(DEFAULT_SIZE[0]), px(DEFAULT_SIZE[1])),
            cx,
        ))),
        display_id: display,
        window_min_size: Some(size(px(MIN_SIZE[0]), px(MIN_SIZE[1]))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    let on_pick: Option<Box<dyn FnOnce(String, i32, &mut App)>> = Some(Box::new(on_pick));
    if let Err(e) = rf_ui::root::open(options, cx, move |window, cx| {
        crate::glass::keep_out_of_capture(crate::look::window::hwnd_of(window));
        cx.new(|cx| IconPickerView::new(file, start_index, on_pick, window, cx))
    }) {
        log::error!("icon picker window: {e:#}");
    }
}

struct IconPickerView {
    source: String,
    path_input: Entity<InputState>,
    total: usize,
    page: usize,
    icons: Vec<(usize, Arc<RenderImage>)>,
    selected: Option<usize>,
    loading: bool,
    load_seq: u64,
    on_pick: Option<Box<dyn FnOnce(String, i32, &mut App)>>,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    focus: FocusHandle,
}

impl IconPickerView {
    fn new(
        start_file: String,
        start_index: i32,
        on_pick: Option<Box<dyn FnOnce(String, i32, &mut App)>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_path = start_file.clone();
        let path_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(r"%SystemRoot%\System32\shell32.dll");
            input.set_value(initial_path, window, cx);
            input
        });
        cx.subscribe_in(&path_input, window, |this, input, ev: &InputEvent, _window, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                let raw = input.read(cx).value().trim().to_string();
                if !raw.is_empty() {
                    this.load_source(raw, Some(0), cx);
                }
            }
        })
        .detach();
        let mut view = Self {
            source: start_file.clone(),
            path_input,
            total: 0,
            page: 0,
            icons: Vec::new(),
            selected: (start_index >= 0).then_some(start_index as usize),
            loading: true,
            load_seq: 0,
            on_pick,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            focus: cx.focus_handle(),
        };
        view.load_source(start_file, Some(start_index), cx);
        window.focus(&view.focus, cx);
        window.activate_window();
        view
    }

    fn hwnd(window: &Window) -> isize {
        crate::look::window::hwnd_of(window)
    }

    fn retire_icons(&mut self, cx: &mut Context<Self>) {
        let old = std::mem::take(&mut self.icons);
        if !old.is_empty() {
            cx.defer(move |cx| {
                for (_, im) in old {
                    cx.drop_image(im, None);
                }
            });
        }
    }

    fn load_source(&mut self, file: String, initial_index: Option<i32>, cx: &mut Context<Self>) {
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        self.source = file.clone();
        self.loading = true;
        self.retire_icons(cx);
        let task = cx.background_spawn(async move {
            let total = icon_count(&file);
            let target_page = initial_index.map_or(0, |idx| page_for_index(idx, total));
            let (start, count) = page_range(target_page, total);
            let raw = extract_range(&file, start, count, EXTRACT_PX);
            (total, target_page, raw)
        });
        cx.spawn(async move |this, cx| {
            let (total, page, raw) = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.load_seq != seq {
                    return;
                }
                v.total = total;
                v.page = page;
                v.loading = false;
                v.icons = raw
                    .into_iter()
                    .filter_map(|(idx, bgra)| to_render_image(&bgra).map(|im| (idx, im)))
                    .collect();
                if total == 0 {
                    v.selected = None;
                } else if let Some(idx) = initial_index.filter(|&i| i >= 0 && (i as usize) < total) {
                    v.selected = Some(idx as usize);
                } else if v.selected.is_none_or(|s| s >= total) {
                    v.selected = v.icons.first().map(|(idx, _)| *idx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn load_page(&mut self, page: usize, cx: &mut Context<Self>) {
        let pages = page_count(self.total);
        let target = page.min(pages.saturating_sub(1));
        if target == self.page && !self.loading {
            return;
        }
        self.load_seq = self.load_seq.wrapping_add(1);
        let seq = self.load_seq;
        self.page = target;
        self.loading = true;
        self.retire_icons(cx);
        let file = self.source.clone();
        let total = self.total;
        let task = cx.background_spawn(async move {
            let (start, count) = page_range(target, total);
            extract_range(&file, start, count, EXTRACT_PX)
        });
        cx.spawn(async move |this, cx| {
            let raw = task.await;
            let _ = this.update(cx, |v, cx| {
                if v.load_seq != seq {
                    return;
                }
                v.loading = false;
                v.icons = raw
                    .into_iter()
                    .filter_map(|(idx, bgra)| to_render_image(&bgra).map(|im| (idx, im)))
                    .collect();
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = Self::hwnd(window);
        let title = t!("Simge dosyası seç").to_string();
        let icon_files = t!("Simge dosyaları").to_string();
        let all_files = t!("Tüm dosyalar").to_string();
        let (tx, rx) = futures::channel::oneshot::channel();
        rf_win::sta::run(move |_| {
            let filters = [(icon_files.as_str(), "*.ico;*.dll;*.exe;*.icl"), (all_files.as_str(), "*.*")];
            let picked = rf_win::dialogs::pick(
                windows::Win32::Foundation::HWND(owner as *mut _),
                &title,
                rf_win::dialogs::Pick::File { filters: &filters },
            );
            let _ = tx.send(picked);
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Some(path)) = rx.await {
                let raw = path.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |v, window, cx| {
                    v.path_input.update(cx, |input, cx| input.set_value(raw.clone(), window, cx));
                    v.load_source(raw, Some(0), cx);
                });
            }
        })
        .detach();
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else { return };
        let file = self.source.clone();
        self.retire_icons(cx);
        if let Some(cb) = self.on_pick.take() {
            cx.defer(move |cx| cb(file, index as i32, cx));
        }
        window.remove_window();
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_pick = None;
        self.retire_icons(cx);
        window.remove_window();
    }
}

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

fn short_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

impl Render for IconPickerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        if crate::glass::shown(Self::hwnd(window)) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            let h = Self::hwnd(window);
            if h != 0 {
                rf_win::window::set_dark_mode(h, p.dark);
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
            |v: &mut IconPickerView| &mut v.glass,
        );
        let title = t!("Simge seç");
        window.set_window_title(title);

        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let pages = page_count(self.total);
        let cur_page = self.page;
        let selected = self.selected;

        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .min_w(px(82.))
                .h(px(30.))
                .px_3()
                .flex()
                .items_center()
                .justify_center()
                .rounded(theme::RADIUS_SM)
                .text_sm()
                .cursor_pointer()
                .when(primary, |d| d.bg(p.accent).text_color(p.accent_text).border_2().border_color(transparent_black()))
                .when(!primary, |d| d.bg(p.hover).border_1().border_color(p.border))
                .when(primary, |d| d.hover(|s| p.dialog_primary_hover(s)).active(|s| s.bg(p.dialog_colored_button(p.accent, true))))
                .when(!primary, |d| d.hover(|s| s.bg(p.dialog_button_hover())).active(|s| s.bg(p.dialog_button_pressed())))
                .child(label)
        };

        let presets = h_flex().gap_1p5().flex_wrap().children(PRESETS.iter().enumerate().map(|(i, &(label, path))| {
            let active = self.source.eq_ignore_ascii_case(path)
                || short_name(&self.source).eq_ignore_ascii_case(label);
            let path_s = path.to_string();
            div()
                .id(("icon-preset", i))
                .px_2p5()
                .py(px(4.))
                .rounded(px(999.))
                .text_xs()
                .cursor_pointer()
                .border_1()
                .when(active, |d| d.bg(p.accent.opacity(0.18)).border_color(p.accent).text_color(p.text).font_weight(FontWeight::SEMIBOLD))
                .when(!active, |d| d.bg(p.hover).border_color(p.border).text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
                .child(label)
                .on_click(cx.listener(move |v, _, window, cx| {
                    let s = path_s.clone();
                    v.path_input.update(cx, |input, cx| input.set_value(s.clone(), window, cx));
                    v.load_source(s, Some(0), cx);
                }))
        }));

        let grid_content: AnyElement = if self.loading {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(p.text_secondary)
                .child(t!("Simgeler yükleniyor…"))
                .into_any_element()
        } else if self.icons.is_empty() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(p.text_secondary)
                .child(t!("Bu dosyada simge bulunamadı."))
                .into_any_element()
        } else {
            div()
                .id("icon-grid-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_2()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_1p5()
                        .children(self.icons.iter().map(|(idx, im)| {
                            let idx = *idx;
                            let is_sel = selected == Some(idx);
                            div()
                                .id(("icon-tile", idx))
                                .size(px(54.))
                                .rounded(theme::RADIUS_SM)
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(2.))
                                .cursor_pointer()
                                .border_1()
                                .when(is_sel, |d| d.bg(p.accent.opacity(0.22)).border_color(p.accent))
                                .when(!is_sel, |d| d.border_color(transparent_black()).hover(|s| s.bg(p.hover).border_color(p.border)))
                                .child(img(im.clone()).size(px(32.)).object_fit(ObjectFit::Contain))
                                .child(div().text_size(px(10.)).text_color(p.text_secondary).child(format!("#{idx}")))
                                .on_click(cx.listener(move |v, ev: &ClickEvent, window, cx| {
                                    v.selected = Some(idx);
                                    if ev.click_count() >= 2 {
                                        v.confirm(window, cx);
                                    } else {
                                        cx.notify();
                                    }
                                }))
                        })),
                )
                .into_any_element()
        };

        let status = match (selected, self.total) {
            (Some(idx), n) if n > 0 => format!("{}, #{idx} ({n})", short_name(&self.source)),
            (_, n) if n > 0 => format!("{} ({n})", short_name(&self.source)),
            _ => short_name(&self.source),
        };

        v_flex()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, ev: &KeyDownEvent, window, cx| match ev.keystroke.key.as_str() {
                "escape" => v.cancel(window, cx),
                "enter" => {
                    if !v.path_input.read(cx).focus_handle(cx).is_focused(window) {
                        v.confirm(window, cx);
                    }
                }
                _ => {}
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
                            .child(Icon::new(L::Palette).size(icon::SM))
                            .child(div().flex_1().min_w_0().truncate().child(title)),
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
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().flex_1().min_w_0().child(crate::text_menu::input(&self.path_input)))
                            .child(
                                button("icon-browse", t!("Gözat…"), false)
                                    .on_click(cx.listener(|v, _, window, cx| v.browse(window, cx))),
                            ),
                    )
                    .child(presets)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .rounded(theme::RADIUS)
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(p.border)
                            .child(grid_content),
                    ),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .items_center()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(p.text_secondary).child(status))
                    .when(pages > 1, |d| {
                        d.child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div()
                                        .id("icon-prev")
                                        .size(px(28.))
                                        .rounded(theme::RADIUS_SM)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(p.hover)
                                        .border_1()
                                        .border_color(p.border)
                                        .when(cur_page == 0, |b| b.opacity(0.4))
                                        .when(cur_page > 0, |b| {
                                            b.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                                                v.load_page(cur_page.saturating_sub(1), cx);
                                            }))
                                        })
                                        .child(Icon::new(L::ChevronLeft).size(icon::SM)),
                                )
                                .child(
                                    div()
                                        .px_1()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child(format!("{} / {}", cur_page + 1, pages)),
                                )
                                .child(
                                    div()
                                        .id("icon-next")
                                        .size(px(28.))
                                        .rounded(theme::RADIUS_SM)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(p.hover)
                                        .border_1()
                                        .border_color(p.border)
                                        .when(cur_page + 1 >= pages, |b| b.opacity(0.4))
                                        .when(cur_page + 1 < pages, |b| {
                                            b.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                                                v.load_page(cur_page + 1, cx);
                                            }))
                                        })
                                        .child(Icon::new(L::ChevronRight).size(icon::SM)),
                                ),
                        )
                    })
                    .child(
                        button("icon-ok", t!("Tamam"), true)
                            .when(selected.is_none(), |b| b.opacity(0.5))
                            .on_click(cx.listener(|v, _, window, cx| v.confirm(window, cx))),
                    )
                    .child(
                        button("icon-cancel", t!("İptal"), false)
                            .on_click(cx.listener(|v, _, window, cx| v.cancel(window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{PAGE_SIZE, page_count, page_for_index, page_range, short_name};

    #[test]
    fn pagination_math_handles_empty_negative_and_boundaries() {
        assert_eq!(page_count(0), 1);
        assert_eq!(page_count(1), 1);
        assert_eq!(page_count(PAGE_SIZE), 1);
        assert_eq!(page_count(PAGE_SIZE + 1), 2);
        assert_eq!(page_count(334), 5);

        assert_eq!(page_for_index(-5, 334), 0);
        assert_eq!(page_for_index(0, 334), 0);
        assert_eq!(page_for_index(PAGE_SIZE as i32 - 1, 334), 0);
        assert_eq!(page_for_index(PAGE_SIZE as i32, 334), 1);
        assert_eq!(page_for_index(999, 334), 4);
        assert_eq!(page_for_index(3, 0), 0);

        assert_eq!(page_range(0, 334), (0, PAGE_SIZE));
        assert_eq!(page_range(4, 334), (PAGE_SIZE * 4, 334 - PAGE_SIZE * 4));
        assert_eq!(page_range(5, 334), (0, 0));
    }

    #[test]
    fn short_name_strips_directory_and_env_prefix() {
        assert_eq!(short_name(r"%SystemRoot%\System32\shell32.dll"), "shell32.dll");
        assert_eq!(short_name(r"C:\Tools\app.ico"), "app.ico");
    }
}
