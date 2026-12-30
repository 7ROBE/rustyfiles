use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gpui::*;
use rf_ui::tokens::icon;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::model::IconSource;
use rf_win::lockers::{Holdings, ProcessOwnerKind};

use crate::theme::Palette;

pub const LAUNCH_ARG: &str = "--locksmith";
const WIN_W: f32 = 680.0;
const WIN_H: f32 = 500.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LockerGroup {
    pub pid: u32,
    pub name: String,
    pub exe: Option<PathBuf>,
    pub user: String,
    pub user_sid: String,
    pub owner_kind: ProcessOwnerKind,
    pub can_close: bool,
    pub files: Vec<PathBuf>,
    pub folder_lock: bool,
}

impl LockerGroup {
    pub fn file_count(&self) -> usize {
        self.files.len() + usize::from(self.folder_lock && self.files.is_empty())
    }

    pub fn is_system_user(&self) -> bool {
        self.owner_kind == ProcessOwnerKind::System
    }
}

pub(crate) fn format_paths_header(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return "No files selected".into();
    }
    let first = paths[0]
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| paths[0].parent().map(|p| p.display().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| paths[0].display().to_string());
    if paths.len() == 1 {
        first
    } else {
        format!("{first}; +{}", paths.len() - 1)
    }
}

fn insert_base<'a>(map: &'a mut BTreeMap<u32, LockerGroup>, pid: u32, name: &str, can_close: bool) -> &'a mut LockerGroup {
    map.entry(pid).or_insert_with(|| LockerGroup {
        pid,
        name: if name.is_empty() { format!("PID {pid}") } else { name.to_string() },
        exe: None,
        user: String::new(),
        user_sid: String::new(),
        owner_kind: ProcessOwnerKind::Unknown,
        can_close,
        files: Vec::new(),
        folder_lock: false,
    })
}

pub(crate) fn group_holdings(h: &Holdings, modules: &[(u32, String, PathBuf)]) -> Vec<LockerGroup> {
    let mut map: BTreeMap<u32, LockerGroup> = BTreeMap::new();

    for hf in &h.files {
        for l in &hf.lockers {
            let entry = insert_base(&mut map, l.pid, &l.name, rf_win::lockers::can_close(l));
            if !entry.files.contains(&hf.path) {
                entry.files.push(hf.path.clone());
            }
        }
    }
    for l in &h.folder_lockers {
        let entry = insert_base(&mut map, l.pid, &l.name, rf_win::lockers::can_close(l));
        entry.folder_lock = true;
    }
    for (pid, name, mod_path) in modules {
        let l = rf_win::lockers::Locker { pid: *pid, name: name.clone() };
        let entry = insert_base(&mut map, *pid, name, rf_win::lockers::can_close(&l));
        if !entry.files.contains(mod_path) {
            entry.files.push(mod_path.clone());
        }
    }

    let mut out: Vec<LockerGroup> = map.into_values().collect();
    for g in &mut out {
        g.files.sort_by(|a, b| a.to_string_lossy().to_lowercase().cmp(&b.to_string_lossy().to_lowercase()));
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
    out
}

fn enrich_groups(mut groups: Vec<LockerGroup>) -> Vec<LockerGroup> {
    for g in &mut groups {
        let meta = rf_win::lockers::process_meta(g.pid);
        g.exe = meta.exe;
        g.user = meta.user;
        g.user_sid = meta.user_sid;
        if let Some(kind) = meta.owner_kind {
            g.owner_kind = kind;
        }
    }
    groups
}

fn bgra_to_image(b: rf_win::thumbs::Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

pub fn read_paths_from_arg(arg_path: &str) -> Vec<PathBuf> {
    let p = PathBuf::from(arg_path);
    if p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("rf-locksmith-") && n.ends_with(".txt"))
        && let Ok(text) = std::fs::read_to_string(&p)
    {
        let _ = std::fs::remove_file(&p);
        let list: Vec<PathBuf> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(PathBuf::from)
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    if p.as_os_str().is_empty() { Vec::new() } else { vec![p] }
}

pub fn open(paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(WIN_W), px(WIN_H)), cx))),
        display_id: display,
        window_min_size: Some(size(px(480.), px(320.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    if let Err(e) = rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
        }
        cx.new(|cx| LocksmithView::new(hwnd, paths, window, cx))
    }) {
        log::warn!("locksmith: could not open window: {e:#}");
    }
}

#[derive(Clone)]
enum ActiveDialog {
    SelectedPaths,
    ProcessFiles { name: String, pid: u32, files: Vec<String> },
    ConfirmEndTask { pid: u32, name: String, user: String, user_sid: String, owner_kind: ProcessOwnerKind },
}

struct LocksmithView {
    hwnd: isize,
    paths: Vec<PathBuf>,
    is_elevated: bool,
    scanning: bool,
    partial: bool,
    error: Option<String>,
    scan_time: SystemTime,
    groups: Vec<LockerGroup>,
    expanded: HashSet<u32>,
    icons: HashMap<u32, Arc<RenderImage>>,
    dialog: Option<ActiveDialog>,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _scan_task: Option<Task<()>>,
    _watch_task: Option<Task<()>>,
    _icon_tasks: Vec<Task<()>>,
}

impl LocksmithView {
    fn new(hwnd: isize, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let is_elevated = rf_win::lockers::is_process_elevated();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut me = Self {
            hwnd,
            paths,
            is_elevated,
            scanning: true,
            partial: false,
            error: None,
            scan_time: SystemTime::now(),
            groups: Vec::new(),
            expanded: HashSet::new(),
            icons: HashMap::new(),
            dialog: None,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _scan_task: None,
            _watch_task: None,
            _icon_tasks: Vec::new(),
        };
        me.rescan(cx);
        me
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        self.scanning = true;
        self.error = None;
        self.dialog = None;
        self.groups.clear();
        self._watch_task = None;
        let targets = self.paths.clone();
        self._scan_task = Some(cx.spawn(async move |this, cx| {
            let started = SystemTime::now();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let h = rf_win::lockers::holdings(&targets).unwrap_or_default();
                    let mut extra = rf_win::lockers::nt_handle_holders(&targets);
                    extra.extend(rf_win::lockers::module_holders(&targets));
                    let groups = enrich_groups(group_holdings(&h, &extra));
                    Ok::<(Vec<LockerGroup>, bool), anyhow::Error>((groups, h.partial))
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.scanning = false;
                me.scan_time = started;
                match result {
                    Ok((groups, partial)) => {
                        me.partial = partial;
                        me.groups = groups;
                        me.load_icons(cx);
                        me.start_exit_watcher(cx);
                    }
                    Err(e) => {
                        log::warn!("locksmith: scan failed: {e:#}");
                        me.error = Some(format!("Unable to query locked handles: {e}"));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_icons(&mut self, cx: &mut Context<Self>) {
        self._icon_tasks.clear();
        for g in &self.groups {
            if self.icons.contains_key(&g.pid) {
                continue;
            }
            let Some(exe) = g.exe.clone() else { continue };
            let pid = g.pid;
            let task = cx.spawn(async move |this, cx| {
                let chain = vec![IconSource::File(exe)];
                let bgra = cx
                    .background_executor()
                    .spawn(async move { icon_bgra_chain(&chain, 32).ok() })
                    .await;
                if let Some(img) = bgra.and_then(bgra_to_image) {
                    let _ = this.update(cx, |me, cx| {
                        me.icons.insert(pid, img);
                        cx.notify();
                    });
                }
            });
            self._icon_tasks.push(task);
        }
    }

    fn start_exit_watcher(&mut self, cx: &mut Context<Self>) {
        if self.groups.is_empty() {
            self._watch_task = None;
            return;
        }
        let pids: Vec<u32> = self.groups.iter().map(|g| g.pid).collect();
        self._watch_task = Some(cx.spawn(async move |this, cx| {
            let mut live_pids = pids;
            loop {
                cx.background_executor().timer(Duration::from_millis(600)).await;
                let check = live_pids.clone();
                let dead: Vec<u32> = cx
                    .background_executor()
                    .spawn(async move {
                        check.into_iter().filter(|&pid| !rf_win::lockers::running(pid)).collect()
                    })
                    .await;
                if !dead.is_empty() {
                    live_pids.retain(|p| !dead.contains(p));
                    let keep = this
                        .update(cx, |me, cx| {
                            me.groups.retain(|g| !dead.contains(&g.pid));
                            if let Some(ActiveDialog::ConfirmEndTask { pid, .. }) = &me.dialog
                                && dead.contains(pid)
                            {
                                me.dialog = None;
                            }
                            cx.notify();
                            !me.groups.is_empty()
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            }
        }));
    }

    fn execute_end_task(&mut self, pid: u32, cx: &mut Context<Self>) {
        let scan_time = self.scan_time;
        self.dialog = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let removed = cx
                .background_executor()
                .spawn(async move {
                    if rf_win::lockers::began_after(pid, scan_time) || !rf_win::lockers::running(pid) {
                        return true;
                    }
                    rf_win::lockers::end(pid).is_ok() || !rf_win::lockers::running(pid)
                })
                .await;
            if removed {
                let _ = this.update(cx, |me, cx| {
                    me.groups.retain(|g| g.pid != pid);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn restart_as_admin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.paths.clone();
        if rf_win::lockers::launch_elevated_locksmith(&paths) {
            window.remove_window();
        } else {
            cx.notify();
        }
    }
}

impl Render for LocksmithView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        if crate::glass::shown(self.hwnd) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            if self.hwnd != 0 {
                rf_win::window::set_dark_mode(self.hwnd, p.dark);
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
            |v: &mut LocksmithView| &mut v.glass,
        );
        let app_title = if self.is_elevated {
            "Administrator: File Locksmith"
        } else {
            "File Locksmith"
        };
        window.set_window_title(app_title);

        let path_desc = format_paths_header(&self.paths);
        let warn_amber = Hsla::from(rgb(0xF59E0B));

        let body: AnyElement = if self.scanning {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_3()
                .child(Icon::new(L::RotateCw).size(px(34.)).text_color(p.accent))
                .child(div().text_xs().text_color(p.text_secondary).child("Scanning processes…"))
                .into_any_element()
        } else if let Some(err) = &self.error {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .child(Icon::new(L::CircleAlert).size(px(28.)).text_color(p.danger))
                .child(div().text_sm().text_color(p.text).text_center().child(err.clone()))
                .into_any_element()
        } else if self.groups.is_empty() {
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2p5()
                .child(
                    div()
                        .id("locksmith-empty-reload")
                        .p_3()
                        .rounded(px(10.))
                        .hover(|s| s.bg(p.hover))
                        .cursor_pointer()
                        .text_color(p.text_secondary)
                        .child(Icon::new(L::Search).size(px(32.)))
                        .tooltip(|_, cx| rf_ui::tooltip::label("Reload", cx))
                        .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                )
                .child(div().text_sm().text_color(p.text_secondary).child("No results"))
                .into_any_element()
        } else {
            div()
                .id("locksmith-list")
                .flex_1()
                .overflow_y_scroll()
                .px_4()
                .pb_4()
                .flex()
                .flex_col()
                .gap_1p5()
                .children(self.groups.iter().enumerate().map(|(ix, g)| {
                    let pid = g.pid;
                    let is_open = self.expanded.contains(&pid);
                    let is_sys = g.is_system_user();
                    let proc_icon = self.icons.get(&pid).cloned();
                    let proc_name = g.name.clone();
                    let proc_user = if g.user.is_empty() { g.user_sid.clone() } else { g.user.clone() };
                    let proc_sid = g.user_sid.clone();
                    let owner_kind = g.owner_kind;
                    let file_count = g.file_count();

                    let dlg_name = proc_name.clone();
                    let dlg_files: Vec<String> = if g.files.is_empty() && g.folder_lock {
                        self.paths.iter().map(|p| p.display().to_string()).collect()
                    } else {
                        g.files.iter().map(|f| f.display().to_string()).collect()
                    };

                    let confirm_name = proc_name.clone();
                    let confirm_user = proc_user.clone();
                    let confirm_sid = proc_sid.clone();

                    v_flex()
                        .id(("lock-exp", ix))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.tile_bg)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .id(("lock-exp-hdr", ix))
                                .min_h(px(54.))
                                .px_4()
                                .py_2()
                                .gap_3()
                                .items_center()
                                .justify_between()
                                .hover(|s| s.bg(p.hover))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.expanded.remove(&pid) {
                                        this.expanded.insert(pid);
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap_2p5()
                                        .child(
                                            div()
                                                .size(px(18.))
                                                .flex_shrink_0()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .when_some(proc_icon, |d, img| d.child(gpui::img(img).size(px(18.))))
                                                .when(self.icons.get(&pid).is_none(), |d| {
                                                    d.child(Icon::new(L::AppWindow).size(icon::SM).text_color(p.accent))
                                                }),
                                        )
                                        .child(div().min_w_0().truncate().text_sm().font_weight(FontWeight::MEDIUM).child(proc_name)),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap_2()
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .when(is_sys, |d| {
                                            d.child(
                                                div()
                                                    .id(("lock-sys-warn", ix))
                                                    .p_1()
                                                    .text_color(warn_amber)
                                                    .child(Icon::new(L::TriangleAlert).size(px(15.)))
                                                    .tooltip(|_, cx| {
                                                        rf_ui::tooltip::label(
                                                            "The process belongs to a system user. Closing it may cause the system to malfunction.",
                                                            cx,
                                                        )
                                                    }),
                                            )
                                        })
                                        .child(
                                            div()
                                                .id(("lock-end-task", ix))
                                                .min_w(px(124.))
                                                .px_3()
                                                .py_1p5()
                                                .rounded(px(6.))
                                                .border_1()
                                                .border_color(p.border)
                                                .bg(p.card_bg)
                                                .hover(|s| s.bg(p.hover))
                                                .cursor_pointer()
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .gap_2()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(Icon::new(L::CircleX).size(px(14.)))
                                                .child("End task")
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.dialog = Some(ActiveDialog::ConfirmEndTask {
                                                        pid,
                                                        name: confirm_name.clone(),
                                                        user: confirm_user.clone(),
                                                        user_sid: confirm_sid.clone(),
                                                        owner_kind,
                                                    });
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .size(px(22.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_color(p.text_secondary)
                                                .child(Icon::new(if is_open { L::ChevronUp } else { L::ChevronDown }).size(px(14.))),
                                        ),
                                ),
                        )
                        .when(is_open, |d| {
                            d.child(
                                v_flex()
                                    .border_t_1()
                                    .border_color(p.border)
                                    .bg(p.card_bg)
                                    .child(
                                        h_flex()
                                            .min_h(px(44.))
                                            .px_5()
                                            .py_2()
                                            .items_center()
                                            .justify_between()
                                            .border_b_1()
                                            .border_color(p.border)
                                            .child(div().text_sm().child("Process ID"))
                                            .child(div().text_sm().text_color(p.text_secondary).child(pid.to_string())),
                                    )
                                    .child(
                                        h_flex()
                                            .min_h(px(44.))
                                            .px_5()
                                            .py_2()
                                            .items_center()
                                            .justify_between()
                                            .border_b_1()
                                            .border_color(p.border)
                                            .child(div().text_sm().child("User"))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(p.text_secondary)
                                                    .truncate()
                                                    .child(if proc_user.is_empty() { "Unknown".to_string() } else { proc_user }),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .min_h(px(48.))
                                            .px_5()
                                            .py_2()
                                            .items_center()
                                            .justify_between()
                                            .child(div().text_sm().child(format!("Files ({file_count})")))
                                            .child(
                                                div()
                                                    .id(("lock-show-files", ix))
                                                    .px_3()
                                                    .py_1()
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(p.border)
                                                    .bg(p.tile_bg)
                                                    .hover(|s| s.bg(p.hover))
                                                    .text_xs()
                                                    .cursor_pointer()
                                                    .child("Show files")
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.dialog = Some(ActiveDialog::ProcessFiles {
                                                            name: dlg_name.clone(),
                                                            pid,
                                                            files: dlg_files.clone(),
                                                        });
                                                        cx.notify();
                                                    })),
                                            ),
                                    ),
                            )
                        })
                }))
                .when(self.partial, |d| {
                    d.child(
                        div()
                            .px_2()
                            .pt_1()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child("Note: Folder scans are capped to the first 2,000 files."),
                    )
                })
                .into_any_element()
        };

        let modal: Option<AnyElement> = self.dialog.clone().map(|dlg| {
            let scrim = Hsla { a: 0.50, ..gpui::black() };
            let card_content: AnyElement = match dlg {
                ActiveDialog::SelectedPaths => {
                    let all_paths = self.paths.iter().map(|pt| pt.display().to_string()).collect::<Vec<_>>().join("\n");
                    let copy_text = all_paths.clone();
                    v_flex()
                        .w(px(500.))
                        .max_h(px(360.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.window_bg)
                        .shadow_lg()
                        .p_5()
                        .gap_3()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("Selected file paths"))
                        .child(
                            div()
                                .id("lock-dlg-paths-scroll")
                                .flex_1()
                                .max_h(px(210.))
                                .overflow_y_scroll()
                                .p_2p5()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(p.border)
                                .bg(p.tile_bg)
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(all_paths),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("lock-dlg-copy-paths")
                                        .px_3()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .hover(|s| s.bg(p.hover))
                                        .text_xs()
                                        .cursor_pointer()
                                        .child("Copy")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                        }),
                                )
                                .child(
                                    div()
                                        .id("lock-dlg-close-paths")
                                        .px_4()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .bg(p.accent)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .cursor_pointer()
                                        .child("Close")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dialog = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                ActiveDialog::ProcessFiles { name, pid, files } => {
                    let joined = files.join("\n");
                    let copy_text = joined.clone();
                    v_flex()
                        .w(px(520.))
                        .max_h(px(380.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.window_bg)
                        .shadow_lg()
                        .p_5()
                        .gap_3()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("Files"))
                                .child(div().text_xs().text_color(p.text_secondary).child(format!("{name} (PID {pid})"))),
                        )
                        .child(
                            div()
                                .id("lock-dlg-files-scroll")
                                .flex_1()
                                .max_h(px(230.))
                                .overflow_y_scroll()
                                .p_2p5()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(p.border)
                                .bg(p.tile_bg)
                                .flex()
                                .flex_col()
                                .gap_1()
                                .children(files.into_iter().map(|f| div().text_xs().text_color(p.text_secondary).child(f))),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("lock-dlg-copy-files")
                                        .px_3()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .hover(|s| s.bg(p.hover))
                                        .text_xs()
                                        .cursor_pointer()
                                        .child("Copy")
                                        .on_click(move |_, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                                        }),
                                )
                                .child(
                                    div()
                                        .id("lock-dlg-close-files")
                                        .px_4()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .bg(p.accent)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .cursor_pointer()
                                        .child("Close")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dialog = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element()
                }
                ActiveDialog::ConfirmEndTask { pid, name, user, user_sid, owner_kind } => {
                    let owner_name = if user.is_empty() { user_sid } else { user };
                    let msg = if owner_kind == ProcessOwnerKind::OtherUser && !owner_name.is_empty() {
                        format!("This process belongs to {owner_name}. Unsaved data may be lost.")
                    } else {
                        "Unsaved data in this process may be lost.".to_string()
                    };
                    let show_sys_warn = owner_kind == ProcessOwnerKind::System;
                    v_flex()
                        .w(px(420.))
                        .rounded(px(10.))
                        .border_1()
                        .border_color(p.border)
                        .bg(p.window_bg)
                        .shadow_lg()
                        .p_5()
                        .gap_3()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child("End task?"))
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(name))
                        .child(div().text_sm().text_color(p.text_secondary).child(msg))
                        .when(show_sys_warn, |d| {
                            d.child(
                                div()
                                    .text_sm()
                                    .text_color(warn_amber)
                                    .child("The process belongs to a system user. Closing it may cause the system to malfunction."),
                            )
                        })
                        .child(
                            h_flex()
                                .pt_2()
                                .justify_end()
                                .gap_2()
                                .child(
                                    div()
                                        .id("lock-confirm-end")
                                        .px_4()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .bg(p.accent)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .cursor_pointer()
                                        .child("End task")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.execute_end_task(pid, cx);
                                        })),
                                )
                                .child(
                                    div()
                                        .id("lock-confirm-cancel")
                                        .px_4()
                                        .py_1p5()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .hover(|s| s.bg(p.hover))
                                        .text_xs()
                                        .cursor_pointer()
                                        .child("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.dialog = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .into_any_element()
                }
            };

            div()
                .id("lock-modal-scrim")
                .absolute()
                .inset_0()
                .bg(scrim)
                .flex()
                .items_center()
                .justify_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    }),
                )
                .child(card_content)
                .into_any_element()
        });

        div()
            .id("locksmith-root")
            .relative()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if this.dialog.is_some() {
                        this.dialog = None;
                        cx.notify();
                    } else {
                        window.remove_window();
                    }
                    cx.stop_propagation();
                } else if ev.keystroke.key == "f5" {
                    this.rescan(cx);
                    cx.stop_propagation();
                }
            }))
            .child(
                v_flex()
                    .size_full()
                    .gap_2()
                    .child(
                        h_flex()
                            .h(px(40.))
                            .px_3p5()
                            .items_center()
                            .justify_between()
                            .child(
                                h_flex()
                                    .flex_1()
                                    .gap_2()
                                    .items_center()
                                    .window_control_area(WindowControlArea::Drag)
                                    .child(Icon::new(L::LockOpen).size(icon::SM).text_color(p.accent))
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(app_title)),
                            )
                            .child(
                                div()
                                    .id("locksmith-close")
                                    .size(px(26.))
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(p.text_secondary)
                                    .hover(|s| s.bg(p.danger).text_color(gpui::white()))
                                    .cursor_pointer()
                                    .child(Icon::new(L::X).size(px(13.)))
                                    .on_click(|_, window, _| window.remove_window()),
                            ),
                    )
                    .child(
                        h_flex()
                            .px_4()
                            .py_1()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .id("locksmith-paths-btn")
                                    .flex_1()
                                    .min_w_0()
                                    .py_1()
                                    .px_1p5()
                                    .rounded(px(6.))
                                    .hover(|s| s.bg(p.hover))
                                    .cursor_pointer()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(path_desc)
                                    .tooltip(|_, cx| rf_ui::tooltip::label("Click to see the entire list of paths.", cx))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.dialog = Some(ActiveDialog::SelectedPaths);
                                        cx.notify();
                                    })),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .id("locksmith-reload")
                                            .size(px(32.))
                                            .rounded(px(6.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_color(p.text)
                                            .hover(|s| s.bg(p.hover))
                                            .cursor_pointer()
                                            .child(Icon::new(L::RotateCw).size(px(15.)))
                                            .tooltip(|_, cx| rf_ui::tooltip::label("Reload", cx))
                                            .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                                    )
                                    .when(!self.is_elevated, |d| {
                                        d.child(
                                            div()
                                                .id("locksmith-admin")
                                                .size(px(32.))
                                                .rounded(px(6.))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .text_color(p.text)
                                                .hover(|s| s.bg(p.hover))
                                                .cursor_pointer()
                                                .child(Icon::new(L::ShieldCheck).size(px(15.)))
                                                .tooltip(|_, cx| rf_ui::tooltip::label("Restart as administrator", cx))
                                                .on_click(cx.listener(|this, _, window, cx| {
                                                    this.restart_as_admin(window, cx);
                                                })),
                                        )
                                    }),
                            ),
                    )
                    .child(body),
            )
            .children(modal)
    }
}

#[cfg(test)]
mod tests {
    use super::{format_paths_header, group_holdings};
    use rf_win::lockers::{HeldFile, Holdings, Locker};
    use std::path::PathBuf;

    #[test]
    fn groups_files_modules_and_formats_header_like_powertoys() {
        assert_eq!(format_paths_header(&[]), "No files selected");
        assert_eq!(format_paths_header(&[PathBuf::from(r"C:\tmp\demo.pkg")]), "demo.pkg");
        assert_eq!(
            format_paths_header(&[PathBuf::from(r"C:\tmp\a.txt"), PathBuf::from(r"C:\tmp\b.txt"), PathBuf::from(r"C:\tmp\c.txt")]),
            "a.txt; +2"
        );
        let h = Holdings {
            files: vec![HeldFile {
                path: PathBuf::from(r"C:\tmp\a.txt"),
                lockers: vec![Locker { pid: 42, name: "notepad.exe".into() }],
            }],
            folder_lockers: vec![Locker { pid: 77, name: "pwsh.exe".into() }],
            partial: false,
        };
        let mods = vec![(42, "notepad.exe".into(), PathBuf::from(r"C:\tmp\plugin.dll"))];
        let g = group_holdings(&h, &mods);
        assert_eq!(g.len(), 2);
        assert_eq!(g[0].pid, 42);
        assert_eq!(g[0].file_count(), 2);
        assert_eq!(g[1].pid, 77);
        assert_eq!(g[1].file_count(), 1);
    }
}
