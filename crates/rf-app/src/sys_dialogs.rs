//! Native HyperGlass System Utility Dialogs (`rf-app`, Milestone 8):
//! - **About Windows (`--winver`):** Natively draggable, live HyperGlass 2-column `fastfetch`-grade
//!   System Dashboard displaying OS/Build/Kernel/Arch, Motherboard/Host, CPU + threads/clock,
//!   GPU + VRAM, live RAM & Swap progress bars, Displays (EDID model, resolution, refresh rate,
//!   Primary badge), Storage disks with live capacity bars, WM/Theme/Font/Cursor, Local IP, Locale,
//!   Shell status, one-click **"Copy specs"**, Refresh, and quick jump to Environment Variables.
//! - **Environment Variables Editor (`--env-vars`):** Natively draggable live HyperGlass dual-tab
//!   User (`HKCU`) & System (`HKLM`) environment editor with search, Add/Edit/Delete, visual
//!   multi-row `PATH` editor (green/red existence indicator, reorder, add/delete), and
//!   `WM_SETTINGCHANGE` broadcast.

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::sys_util::{
    self, EnvEntry, EnvScope, SystemAbout,
};

use crate::t;
use crate::theme::{self, Palette};

pub const WINVER_ARG: &str = "--winver";
pub const ENV_VARS_ARG: &str = "--env-vars";

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

// ============================================================================ About Windows (`winver`)

struct ActiveAbout {
    window: AnyWindowHandle,
}
impl Global for ActiveAbout {}

pub fn close_about(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveAbout>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveAbout>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens the natively draggable HyperGlass `fastfetch`-style About Windows (`winver`) dashboard.
pub fn open_about(cx: &mut App) {
    close_about(cx);
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(780.), px(580.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(640.), px(480.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| AboutWindowsView::new(window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveAbout { window: win });
        }
        Err(e) => log::warn!("about windows dialog: could not open window: {e:#}"),
    }
}

struct AboutWindowsView {
    info: Option<SystemAbout>,
    copied: bool,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
}

impl AboutWindowsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveAbout>() {
                cx.remove_global::<ActiveAbout>();
            }
            true
        });
        window.focus(&focus, cx);
        window.activate_window();

        let mut view = Self {
            info: None,
            copied: false,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
        };
        view.refresh(cx);
        view
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.copied = false;
        cx.spawn(async move |this, cx| {
            let info = cx.background_executor().spawn(async { sys_util::read_system_about() }).await;
            let _ = this.update(cx, |me, cx| {
                me.info = Some(info);
                cx.notify();
            });
        })
        .detach();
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
            |v: &mut AboutWindowsView| &mut v.glass,
        );

        let title = t!("Windows Hakkında");
        window.set_window_title(title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let ok_green: Hsla = rgb(0x22C55E).into();
        let warn_amber: Hsla = rgb(0xF59E0B).into();
        let high_red: Hsla = rgb(0xEF4444).into();

        let bar_color = |pct: u8| -> Hsla {
            if pct >= 85 {
                high_red
            } else if pct >= 70 {
                warn_amber
            } else {
                p.accent
            }
        };

        let spec_row = |ic: L, lbl: &'static str, val: String| {
            h_flex()
                .justify_between()
                .items_center()
                .gap_3()
                .py(px(5.))
                .border_b_1()
                .border_color(p.divider)
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .flex_shrink_0()
                        .child(Icon::new(ic).size(px(12.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text_secondary).child(lbl)),
                )
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).truncate().text_right().child(val))
        };

        let card = |heading: &'static str, ic: L| {
            v_flex()
                .p_3()
                .gap_1p5()
                .rounded(theme::RADIUS)
                .bg(p.card_bg)
                .border_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .pb_1()
                        .child(Icon::new(ic).size(px(13.)).text_color(p.accent))
                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(heading)),
                )
        };

        let body: AnyElement = if let Some(ref i) = self.info {
            let cpu_line = match (i.cpu_threads, i.cpu_mhz) {
                (th, mhz) if th > 0 && mhz > 0 => format!("{} ({th}T @ {:.2} GHz)", i.cpu, mhz as f64 / 1000.0),
                (th, _) if th > 0 => format!("{} ({th}T)", i.cpu),
                _ => i.cpu.clone(),
            };
            let gpu_line = if i.gpu_vram_bytes > 0 {
                format!("{} ({})", i.gpu, sys_util::format_bytes_iec(i.gpu_vram_bytes))
            } else {
                i.gpu.clone()
            };
            let shell_line = if i.shell_active {
                format!("rustyfiles {} · Explorer-free", env!("CARGO_PKG_VERSION"))
            } else {
                format!("rustyfiles {} · Beside Explorer", env!("CARGO_PKG_VERSION"))
            };
            let user_host = format!("{}@{}", i.user_name, i.computer_name);
            let os_title = format!("{} {} ({})", i.os_name, i.display_version, i.arch);
            let kernel_line = format!("WIN32_NT 10.0.{}", i.build_full);
            let ram_frac = (i.ram_used_pct as f32 / 100.0).clamp(0.0, 1.0);
            let swap_pct = if i.swap_total_bytes > 0 {
                ((i.swap_used_bytes as f64 / i.swap_total_bytes as f64) * 100.0).round().clamp(0.0, 100.0) as u8
            } else {
                0
            };
            let swap_frac = (swap_pct as f32 / 100.0).clamp(0.0, 1.0);

            // Stylized 4-pane Windows emblem inside hero badge
            let win_emblem = div()
                .size(px(46.))
                .rounded(theme::RADIUS)
                .bg(p.accent.opacity(0.18))
                .border_1()
                .border_color(p.accent.opacity(0.65))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    v_flex()
                        .gap(px(2.5))
                        .child(
                            h_flex()
                                .gap(px(2.5))
                                .child(div().size(px(9.)).rounded(px(2.)).bg(p.accent))
                                .child(div().size(px(9.)).rounded(px(2.)).bg(p.accent.opacity(0.82))),
                        )
                        .child(
                            h_flex()
                                .gap(px(2.5))
                                .child(div().size(px(9.)).rounded(px(2.)).bg(p.accent.opacity(0.82)))
                                .child(div().size(px(9.)).rounded(px(2.)).bg(p.accent.opacity(0.62))),
                        ),
                );

            let mut left_col = v_flex().flex_1().min_w_0().gap_3();
            let mut hw_card = card(t!("Donanım ve Sistem"), L::Cpu)
                .child(spec_row(L::Cpu, t!("İşlemci"), cpu_line))
                .child(spec_row(L::Monitor, t!("Ekran kartı"), gpu_line));
            if !i.host_board.is_empty() {
                hw_card = hw_card.child(spec_row(L::Server, t!("Anakart"), i.host_board.clone()));
            }
            hw_card = hw_card
                .child(spec_row(L::Terminal, t!("Çekirdek"), kernel_line.clone()))
                .child(spec_row(L::Clock, t!("Çalışma süresi"), sys_util::format_uptime(i.uptime_secs)));
            if !i.local_ip.is_empty() {
                hw_card = hw_card.child(spec_row(L::Network, t!("Yerel IP"), i.local_ip.clone()));
            }
            if !i.locale.is_empty() {
                hw_card = hw_card.child(spec_row(L::Languages, t!("Bölge"), i.locale.clone()));
            }
            left_col = left_col.child(hw_card);

            let mut env_card = card(t!("Kabuk ve Görünüm"), L::Sparkles)
                .child(spec_row(L::Layers, t!("Kabuk"), shell_line))
                .child(spec_row(L::Palette, t!("Tema"), i.wm_theme.clone()))
                .child(spec_row(L::Type, t!("Yazı tipi"), i.font_name.clone()));
            if !i.cursor_name.is_empty() {
                env_card = env_card.child(spec_row(L::MousePointer, t!("İmleç"), i.cursor_name.clone()));
            }
            left_col = left_col.child(env_card);

            let mut right_col = v_flex().flex_1().min_w_0().gap_3();

            // Live Memory & Swap card
            let mut mem_card = card(t!("Bellek ve Takas"), L::Activity).child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .justify_between()
                            .text_xs()
                            .child(div().text_color(p.text_secondary).child(t!("Bellek")))
                            .child(
                                div().font_weight(FontWeight::SEMIBOLD).child(format!(
                                    "{} / {} ({}%)",
                                    sys_util::format_bytes_iec(i.used_ram_bytes),
                                    sys_util::format_bytes_iec(i.total_ram_bytes),
                                    i.ram_used_pct
                                )),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .h(px(6.))
                            .rounded_full()
                            .bg(p.border)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(ram_frac)).rounded_full().bg(bar_color(i.ram_used_pct))),
                    ),
            );
            if i.swap_total_bytes > 0 {
                mem_card = mem_card.child(
                    v_flex()
                        .pt_1p5()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .child(div().text_color(p.text_secondary).child(t!("Takas alanı")))
                                .child(
                                    div().font_weight(FontWeight::MEDIUM).child(format!(
                                        "{} / {} ({swap_pct}%)",
                                        sys_util::format_bytes_iec(i.swap_used_bytes),
                                        sys_util::format_bytes_iec(i.swap_total_bytes)
                                    )),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(5.))
                                .rounded_full()
                                .bg(p.border)
                                .overflow_hidden()
                                .child(div().h_full().w(relative(swap_frac)).rounded_full().bg(p.accent.opacity(0.75))),
                        ),
                );
            }
            right_col = right_col.child(mem_card);

            // Displays card
            if !i.displays.is_empty() {
                let mut disp_card = card(t!("Ekranlar"), L::Monitor);
                for d in &i.displays {
                    disp_card = disp_card.child(
                        h_flex()
                            .px_2()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .items_center()
                                    .min_w_0()
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(d.name.clone()))
                                    .when(d.primary, |el| {
                                        el.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(p.accent.opacity(0.22))
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(p.accent)
                                                .child(t!("Birincil")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .flex_shrink_0()
                                    .child(format!("{}×{} · {} Hz", d.width, d.height, d.refresh_hz)),
                            ),
                    );
                }
                right_col = right_col.child(disp_card);
            }

            // Storage Disks card with live usage bars
            if !i.disks.is_empty() {
                let mut disk_card = card(t!("Depolama"), L::HardDrive);
                for dk in &i.disks {
                    let frac = (dk.used_pct as f32 / 100.0).clamp(0.0, 1.0);
                    let title_lbl = if dk.label.is_empty() {
                        format!("{}:\\ ({})", dk.letter, dk.filesystem)
                    } else {
                        format!("{}:\\ {} · {}", dk.letter, dk.label, dk.filesystem)
                    };
                    disk_card = disk_card.child(
                        v_flex()
                            .gap_1()
                            .py_0p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .gap_2()
                                    .text_xs()
                                    .child(div().font_weight(FontWeight::MEDIUM).truncate().child(title_lbl))
                                    .child(
                                        div().text_color(p.text_secondary).flex_shrink_0().child(format!(
                                            "{} / {} ({}%)",
                                            sys_util::format_bytes_iec(dk.used_bytes),
                                            sys_util::format_bytes_iec(dk.total_bytes),
                                            dk.used_pct
                                        )),
                                    ),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(5.))
                                    .rounded_full()
                                    .bg(p.border)
                                    .overflow_hidden()
                                    .child(div().h_full().w(relative(frac)).rounded_full().bg(bar_color(dk.used_pct))),
                            ),
                    );
                }
                right_col = right_col.child(disk_card);
            }

            div()
                .id("winver-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_4()
                .pt_2()
                .pb_3()
                .child(
                    v_flex()
                        .gap_3()
                        // Hero OS + Host + Live Shell Banner
                        .child(
                            h_flex()
                                .p_3p5()
                                .gap_3()
                                .rounded(theme::RADIUS)
                                .bg(p.card_bg)
                                .border_1()
                                .border_color(p.border)
                                .items_center()
                                .justify_between()
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .items_center()
                                        .min_w_0()
                                        .child(win_emblem)
                                        .child(
                                            v_flex()
                                                .min_w_0()
                                                .gap(px(2.))
                                                .child(div().text_lg().font_weight(FontWeight::BOLD).truncate().child(os_title))
                                                .child(
                                                    h_flex()
                                                        .gap_2()
                                                        .items_center()
                                                        .flex_wrap()
                                                        .text_xs()
                                                        .text_color(p.text_secondary)
                                                        .child(user_host)
                                                        .child("·")
                                                        .child(kernel_line),
                                                ),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .px_2p5()
                                        .py_1()
                                        .rounded_full()
                                        .bg(if i.shell_active { ok_green.opacity(0.16) } else { p.hover })
                                        .border_1()
                                        .border_color(if i.shell_active { ok_green.opacity(0.5) } else { p.border })
                                        .gap_1p5()
                                        .items_center()
                                        .flex_shrink_0()
                                        .child(div().size(px(7.)).rounded_full().bg(if i.shell_active { ok_green } else { p.accent }))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .child(if i.shell_active { "Shell Mode" } else { "Beside Explorer" }),
                                        ),
                                ),
                        )
                        // 2-Column Fastfetch Dashboard Grid
                        .child(h_flex().items_start().gap_3().child(left_col).child(right_col)),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(p.text_secondary)
                .child(t!("Yükleniyor…"))
                .into_any_element()
        };

        v_flex()
            .id("hyperglass-winver")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                if matches!(ev.keystroke.key.as_str(), "escape" | "enter") {
                    cx.stop_propagation();
                    window.remove_window();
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
                            .child(Icon::new(L::Monitor).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(title)),
                    ),
                ),
            )
            .child(body)
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .justify_between()
                    .items_center()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                div()
                                    .id("winver-open-env")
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
                                    .child(Icon::new(L::Terminal).size(px(13.)).text_color(p.text_secondary))
                                    .child(t!("Ortam değişkenleri…"))
                                    .on_click(|_, _, cx| cx.defer(open_env_vars)),
                            )
                            .child(
                                div()
                                    .id("winver-copy")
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
                                    .child(Icon::new(if self.copied { L::Check } else { L::Copy }).size(px(13.)).text_color(if self.copied { ok_green } else { p.text_secondary }))
                                    .child(if self.copied { t!("Kopyalandı") } else { t!("Özellikleri kopyala") })
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_specs(cx))),
                            )
                            .child(
                                div()
                                    .id("winver-refresh")
                                    .size(px(32.))
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.hover)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.dialog_button_hover()))
                                    .child(Icon::new(L::RotateCw).size(px(13.)).text_color(p.text_secondary))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                            ),
                    )
                    .child(
                        div()
                            .id("winver-ok")
                            .min_w(px(90.))
                            .h(px(32.))
                            .px_5()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .cursor_pointer()
                            .hover(|s| p.dialog_primary_hover(s))
                            .child(t!("Tamam"))
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
    }
}

// ============================================================================ Environment Variables Editor

struct ActiveEnvVars {
    window: AnyWindowHandle,
}
impl Global for ActiveEnvVars {}

pub fn close_env_vars(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveEnvVars>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveEnvVars>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens the natively draggable HyperGlass Environment Variables Editor (`--env-vars`).
pub fn open_env_vars(cx: &mut App) {
    close_env_vars(cx);
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(720.), px(590.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(560.), px(460.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| EnvVarsView::new(window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveEnvVars { window: win });
        }
        Err(e) => log::warn!("env vars dialog: could not open window: {e:#}"),
    }
}

struct EnvVarsView {
    scope: EnvScope,
    entries: Vec<EnvEntry>,
    selected_name: Option<String>,
    editing_path: bool,
    path_rows: Vec<(String, bool)>,
    adding_new: bool,
    busy: bool,
    status: Option<(bool, String)>,
    search_input: Entity<InputState>,
    name_input: Entity<InputState>,
    value_input: Entity<InputState>,
    new_path_input: Entity<InputState>,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _subs: Vec<Subscription>,
}

impl EnvVarsView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değişken ara…")));
        let name_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değişken adı")));
        let value_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Değer")));
        let new_path_input = cx.new(|cx| InputState::new(window, cx).placeholder(r"C:\Tools\bin"));
        let focus = cx.focus_handle();
        let sub = cx.subscribe_in(&search_input, window, |_: &mut Self, _, ev: &InputEvent, _, cx| {
            if let InputEvent::Change = ev {
                cx.notify();
            }
        });
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveEnvVars>() {
                cx.remove_global::<ActiveEnvVars>();
            }
            true
        });
        search_input.update(cx, |s, cx| s.focus(window, cx));
        window.activate_window();

        let mut view = Self {
            scope: EnvScope::User,
            entries: Vec::new(),
            selected_name: None,
            editing_path: false,
            path_rows: Vec::new(),
            adding_new: false,
            busy: false,
            status: None,
            search_input,
            name_input,
            value_input,
            new_path_input,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _subs: vec![sub],
        };
        view.reload(cx);
        view
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let scope = self.scope;
        cx.spawn(async move |this, cx| {
            let list = cx.background_executor().spawn(async move { sys_util::list_env(scope) }).await;
            let _ = this.update(cx, |me, cx| {
                me.entries = list.unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    fn select_entry(&mut self, entry: &EnvEntry, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_new = false;
        self.selected_name = Some(entry.name.clone());
        let is_path = entry.name.eq_ignore_ascii_case("PATH");
        self.editing_path = is_path;
        let name = entry.name.clone();
        let val = entry.value.clone();
        self.name_input.update(cx, |s, cx| s.set_value(name, window, cx));
        self.value_input.update(cx, |s, cx| s.set_value(val.clone(), window, cx));
        if is_path {
            let items = sys_util::split_path_list(&val);
            self.path_rows = items.iter().map(|p| (p.clone(), true)).collect();
            cx.spawn(async move |this, cx| {
                let checked = cx
                    .background_executor()
                    .spawn(async move {
                        items.into_iter().map(|p| {
                            let ok = sys_util::path_entry_exists(&p);
                            (p, ok)
                        }).collect::<Vec<_>>()
                    })
                    .await;
                let _ = this.update(cx, |me, cx| {
                    if me.editing_path {
                        me.path_rows = checked;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.status = None;
        cx.notify();
    }

    fn start_new(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding_new = true;
        self.editing_path = false;
        self.selected_name = None;
        self.name_input.update(cx, |s, cx| {
            s.set_value(String::new(), window, cx);
            s.focus(window, cx);
        });
        self.value_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        self.status = None;
        cx.notify();
    }

    fn save_current(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let name = self.name_input.read(cx).value().trim().to_string();
        if name.is_empty() {
            self.status = Some((false, t!("Değişken adı boş olamaz.").to_string()));
            cx.notify();
            return;
        }
        let val = if self.editing_path {
            let parts: Vec<String> = self.path_rows.iter().map(|(p, _)| p.clone()).collect();
            sys_util::join_path_list(&parts)
        } else {
            self.value_input.read(cx).value().to_string()
        };
        let expandable = val.contains('%');
        let scope = self.scope;
        self.busy = true;
        self.status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_util::set_env(scope, &name, &val, expandable) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.adding_new = false;
                        me.status = Some((true, t!("Kaydedildi ve Windows'a bildirildi.").to_string()));
                        me.reload(cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(name) = self.selected_name.clone() else { return };
        let scope = self.scope;
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_util::delete_env(scope, &name) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.selected_name = None;
                        me.editing_path = false;
                        me.status = Some((true, t!("Silindi.").to_string()));
                        me.reload(cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_path_entry(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.new_path_input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let ok = sys_util::path_entry_exists(&raw);
        self.path_rows.push((raw, ok));
        self.new_path_input.update(cx, |s, cx| s.set_value(String::new(), window, cx));
        cx.notify();
    }
}

impl Render for EnvVarsView {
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
            |v: &mut EnvVarsView| &mut v.glass,
        );
        let title = t!("Ortam değişkenleri");
        window.set_window_title(title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let danger: Hsla = rgb(0xDC2626).into();

        let q = self.search_input.read(cx).value().trim().to_ascii_lowercase();
        let filtered: Vec<EnvEntry> = self
            .entries
            .iter()
            .filter(|e| q.is_empty() || e.name.to_ascii_lowercase().contains(&q) || e.value.to_ascii_lowercase().contains(&q))
            .cloned()
            .collect();

        v_flex()
            .id("hyperglass-env-vars")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    window.remove_window();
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
                            .child(Icon::new(L::Terminal).size(icon::SM).text_color(p.accent))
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
                    .gap_2p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                h_flex()
                                    .p(px(3.))
                                    .gap_1()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .child(
                                        div()
                                            .id("env-tab-user")
                                            .px_3()
                                            .py_1()
                                            .rounded(px(5.))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .cursor_pointer()
                                            .when(self.scope == EnvScope::User, |d| d.bg(p.accent).text_color(p.accent_text))
                                            .when(self.scope != EnvScope::User, |d| d.text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
                                            .child(t!("Kullanıcı"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.scope != EnvScope::User {
                                                    this.scope = EnvScope::User;
                                                    this.selected_name = None;
                                                    this.editing_path = false;
                                                    this.adding_new = false;
                                                    this.reload(cx);
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .id("env-tab-sys")
                                            .px_3()
                                            .py_1()
                                            .rounded(px(5.))
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .cursor_pointer()
                                            .when(self.scope == EnvScope::System, |d| d.bg(p.accent).text_color(p.accent_text))
                                            .when(self.scope != EnvScope::System, |d| d.text_color(p.text_secondary).hover(|s| s.text_color(p.text)))
                                            .child(t!("Sistem (Yönetici)"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.scope != EnvScope::System {
                                                    this.scope = EnvScope::System;
                                                    this.selected_name = None;
                                                    this.editing_path = false;
                                                    this.adding_new = false;
                                                    this.reload(cx);
                                                }
                                            })),
                                    ),
                            )
                            .child(div().flex_1().child(crate::text_menu::input(&self.search_input)))
                            .child(
                                div()
                                    .id("env-new")
                                    .h(px(32.))
                                    .px_3()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.accent)
                                    .text_color(p.accent_text)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .cursor_pointer()
                                    .hover(|s| p.dialog_primary_hover(s))
                                    .child(Icon::new(L::Plus).size(px(13.)))
                                    .child(t!("Yeni"))
                                    .on_click(cx.listener(|this, _, window, cx| this.start_new(window, cx))),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_3()
                            .child(
                                div()
                                    .id("env-list-scroll")
                                    .w(px(268.))
                                    .h_full()
                                    .overflow_y_scroll()
                                    .rounded(theme::RADIUS)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .p_1p5()
                                    .child(v_flex().gap(px(2.)).children(filtered.into_iter().enumerate().map(|(i, entry)| {
                                        let picked = self.selected_name.as_deref() == Some(entry.name.as_str());
                                        let e_clone = entry.clone();
                                        v_flex()
                                            .id(("env-row", i))
                                            .px_2p5()
                                            .py_1p5()
                                            .rounded(theme::RADIUS_SM)
                                            .border_1()
                                            .cursor_pointer()
                                            .when(picked, |d| d.bg(p.accent.opacity(0.20)).border_color(p.accent))
                                            .when(!picked, |d| d.border_color(transparent_black()).hover(|s| s.bg(p.hover)))
                                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(entry.name))
                                            .child(div().text_size(px(11.)).text_color(p.text_secondary).truncate().child(entry.value))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.select_entry(&e_clone, window, cx);
                                            }))
                                    }))),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .rounded(theme::RADIUS)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .p_3()
                                    .gap_2p5()
                                    .child(if self.selected_name.is_none() && !self.adding_new {
                                        div()
                                            .flex_1()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_xs()
                                            .text_color(p.text_secondary)
                                            .child(t!("Düzenlemek için soldan bir değişken seçin veya Yeni'ye tıklayın."))
                                            .into_any_element()
                                    } else {
                                        let row_count = self.path_rows.len();
                                        v_flex()
                                            .flex_1()
                                            .min_h_0()
                                            .gap_2()
                                            .child(div().text_xs().text_color(p.text_secondary).child(t!("Değişken adı")))
                                            .child(crate::text_menu::input(&self.name_input))
                                            .child(if self.editing_path {
                                                v_flex()
                                                    .flex_1()
                                                    .min_h_0()
                                                    .gap_1p5()
                                                    .child(div().text_xs().text_color(p.text_secondary).child("PATH"))
                                                    .child(
                                                        h_flex()
                                                            .gap_1p5()
                                                            .child(div().flex_1().child(crate::text_menu::input(&self.new_path_input)))
                                                            .child(
                                                                div()
                                                                    .id("env-path-add")
                                                                    .h(px(32.))
                                                                    .px_3()
                                                                    .rounded(theme::RADIUS_SM)
                                                                    .bg(p.accent)
                                                                    .text_color(p.accent_text)
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::SEMIBOLD)
                                                                    .flex()
                                                                    .items_center()
                                                                    .cursor_pointer()
                                                                    .child(t!("Ekle"))
                                                                    .on_click(cx.listener(|this, _, window, cx| this.add_path_entry(window, cx))),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .id("env-path-scroll")
                                                            .flex_1()
                                                            .min_h_0()
                                                            .overflow_y_scroll()
                                                            .child(v_flex().gap_1().children(self.path_rows.iter().enumerate().map(|(idx, (dir, exists))| {
                                                                let dot_c: Hsla = if *exists { rgb(0x22C55E).into() } else { rgb(0xEF4444).into() };
                                                                h_flex()
                                                                    .px_2()
                                                                    .py_1()
                                                                    .rounded(theme::RADIUS_SM)
                                                                    .bg(p.hover)
                                                                    .border_1()
                                                                    .border_color(p.border)
                                                                    .items_center()
                                                                    .gap_1p5()
                                                                    .child(div().size(px(7.)).rounded_full().bg(dot_c).flex_shrink_0())
                                                                    .child(div().flex_1().min_w_0().text_xs().truncate().child(dir.clone()))
                                                                    .child(
                                                                        div()
                                                                            .id(("path-up", idx))
                                                                            .size(px(22.))
                                                                            .rounded(px(5.))
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .when(idx > 0, |d| {
                                                                                d.cursor_pointer()
                                                                                    .hover(|s| s.bg(p.dialog_button_hover()))
                                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                                        if idx > 0 && idx < this.path_rows.len() {
                                                                                            this.path_rows.swap(idx, idx - 1);
                                                                                            cx.notify();
                                                                                        }
                                                                                    }))
                                                                            })
                                                                            .child(Icon::new(L::ChevronUp).size(px(12.)).text_color(if idx > 0 { p.text_secondary } else { p.border })),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id(("path-down", idx))
                                                                            .size(px(22.))
                                                                            .rounded(px(5.))
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .when(idx + 1 < row_count, |d| {
                                                                                d.cursor_pointer()
                                                                                    .hover(|s| s.bg(p.dialog_button_hover()))
                                                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                                                        if idx + 1 < this.path_rows.len() {
                                                                                            this.path_rows.swap(idx, idx + 1);
                                                                                            cx.notify();
                                                                                        }
                                                                                    }))
                                                                            })
                                                                            .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(if idx + 1 < row_count { p.text_secondary } else { p.border })),
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .id(("path-del", idx))
                                                                            .size(px(22.))
                                                                            .rounded(px(5.))
                                                                            .flex()
                                                                            .items_center()
                                                                            .justify_center()
                                                                            .cursor_pointer()
                                                                            .hover(move |s| s.bg(danger.opacity(0.20)))
                                                                            .child(Icon::new(L::Trash).size(px(12.)).text_color(danger))
                                                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                                                if idx < this.path_rows.len() {
                                                                                    this.path_rows.remove(idx);
                                                                                    cx.notify();
                                                                                }
                                                                            })),
                                                                    )
                                                            }))),
                                                    )
                                                    .into_any_element()
                                            } else {
                                                v_flex()
                                                    .gap_1p5()
                                                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Değer")))
                                                    .child(crate::text_menu::input(&self.value_input))
                                                    .into_any_element()
                                            })
                                            .child(
                                                h_flex()
                                                    .pt_2()
                                                    .justify_between()
                                                    .items_center()
                                                    .child(if self.selected_name.is_some() {
                                                        div()
                                                            .id("env-delete")
                                                            .h(px(30.))
                                                            .px_3()
                                                            .rounded(theme::RADIUS_SM)
                                                            .bg(danger.opacity(0.16))
                                                            .text_color(danger)
                                                            .text_xs()
                                                            .font_weight(FontWeight::MEDIUM)
                                                            .flex()
                                                            .items_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(danger.opacity(0.28)))
                                                            .child(t!("Sil"))
                                                            .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx)))
                                                            .into_any_element()
                                                    } else {
                                                        div().into_any_element()
                                                    })
                                                    .child(
                                                        div()
                                                            .id("env-save")
                                                            .h(px(30.))
                                                            .px_4()
                                                            .rounded(theme::RADIUS_SM)
                                                            .bg(p.accent)
                                                            .text_color(p.accent_text)
                                                            .text_xs()
                                                            .font_weight(FontWeight::SEMIBOLD)
                                                            .flex()
                                                            .items_center()
                                                            .cursor_pointer()
                                                            .hover(|s| p.dialog_primary_hover(s))
                                                            .child(if self.busy { t!("Kaydediliyor…") } else { t!("Kaydet") })
                                                            .on_click(cx.listener(|this, _, _, cx| this.save_current(cx))),
                                                    ),
                                            )
                                            .into_any_element()
                                    }),
                            ),
                    )
                    .when_some(self.status.clone(), |d, (ok, msg)| {
                        let c: Hsla = if ok { rgb(0x22C55E).into() } else { danger };
                        d.child(div().text_xs().text_color(c).child(msg))
                    }),
            )
    }
}
