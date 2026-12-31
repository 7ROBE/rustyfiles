use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures::future::{Either, select};
use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::icon;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::apps::App as AppEntry;
use rf_win::dock::IconSource;
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::startapps;

use super::icons::{self, IconCache};
use super::look::{Env, Palette};
use super::panel_parts::Look;
use super::search::{self, Entry, Files, Selection};
use crate::glass_watch::{self, PopupGlass};
use crate::quick_search::{self, Item, Section, Target};
use crate::search_pipe::{self, Reply};
use crate::settings::Settings;

pub const WIDTH: f32 = 424.0;
pub const MIN_HEIGHT: f32 = 250.0;
pub const MAX_HEIGHT: f32 = 548.0;
const ROW_H: f32 = 54.0;
const COMPOSER_H: f32 = 84.0;
const OUTER_PAD: f32 = 12.0;
const LIST_GAP: f32 = 4.0;
const ICON_SIZE: f32 = 26.0;
const FILES_PATIENCE: Duration = Duration::from_millis(2500);
const OUTCOME_WAIT: Duration = Duration::from_millis(1200);
const MAIN_WAIT_TRIES: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Open,
    ShowInFolder,
    Admin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuAction {
    Open,
    Admin,
    ShowInFolder,
    CopyPath,
    CopyLink,
    RemoveItem,
    ClearHistory,
}

#[derive(Clone)]
struct RowMenu {
    row_ix: usize,
    item: Item,
    actions: Vec<MenuAction>,
}

#[derive(Clone)]
struct DisplayRow {
    entry: Entry,
    subtitle: String,
    is_action: bool,
    removable_history: bool,
    removable_recent: bool,
}

pub struct SearchView {
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    closing: bool,
    anim: Option<(Instant, bool)>,
    input: Entity<InputState>,
    query: String,
    generation: u64,
    local_for: u64,
    local: Vec<Item>,
    files: Vec<Item>,
    files_state: Files,
    files_req: u64,
    best_is_file: bool,
    auto_started: Option<Instant>,
    empty_rows: Vec<DisplayRow>,
    result_rows: Vec<DisplayRow>,
    selection: Selection,
    sel_ix: usize,
    reveal: bool,
    pending: Option<How>,
    scroll: ScrollHandle,
    icons: IconCache,
    icon_scale: f32,
    icon_dark: bool,
    row_menu: Option<RowMenu>,
    notice: Option<String>,
    _search: Option<Task<()>>,
    _files: Option<Task<()>>,
    _starter: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl SearchView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let sub = cx.subscribe_in(&input, window, |this: &mut Self, _, ev: &InputEvent, _, cx| {
            if ev.changes_search() {
                this.on_query_changed(cx);
            }
        });
        let (icon_scale, icon_dark) = cx.try_global::<Env>().map_or((1.0, true), |e| (e.scale, e.dark));
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            closing: false,
            anim: None,
            input,
            query: String::new(),
            generation: 0,
            local_for: 0,
            local: Vec::new(),
            files: Vec::new(),
            files_state: Files::Idle,
            files_req: 0,
            best_is_file: false,
            auto_started: None,
            empty_rows: Vec::new(),
            result_rows: Vec::new(),
            selection: Selection::First,
            sel_ix: 0,
            reveal: false,
            pending: None,
            scroll: ScrollHandle::new(),
            icons: IconCache::default(),
            icon_scale,
            icon_dark,
            row_menu: None,
            notice: None,
            _search: None,
            _files: None,
            _starter: None,
            _subs: vec![sub],
        }
    }

    pub fn desired_size(&self) -> (f32, f32) {
        let rows = self.active_rows().len();
        (WIDTH, panel_height_for(rows, self.notice.is_some()))
    }

    fn active_rows(&self) -> &[DisplayRow] {
        if self.query.trim().is_empty() {
            &self.empty_rows
        } else {
            &self.result_rows
        }
    }

    fn live(&self) -> bool {
        self.shown && !self.closing
    }

    pub fn on_open(&mut self, _dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = Some((Instant::now(), true));
        self.row_menu = None;
        self.notice = None;
        self.pending = None;
        self.query.clear();
        self.local.clear();
        self.files.clear();
        self.result_rows.clear();
        self.files_state = Files::Idle;
        self.selection = Selection::First;
        self.sel_ix = 0;
        self.reveal = true;
        self._search = None;
        self._files = None;
        self._starter = None;
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        quick_search::reload_usage();
        crate::settings_rows::warm();
        self.load_empty_rows(cx);
        cx.notify();
    }

    pub fn on_reopen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shown = true;
        self.closing = false;
        self.anim = None;
        self.row_menu = None;
        self.focus_field(window, cx);
        if search::wants_files(&self.query) {
            self.run_local(cx);
            self.request_files(cx);
        } else {
            self.load_empty_rows(cx);
        }
        cx.notify();
    }

    pub fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        self.focus_field(window, cx);
        cx.notify();
    }

    pub fn on_close(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.closing = true;
        self.row_menu = None;
        self._search = None;
        self._files = None;
        self._starter = None;
        self.anim = Some((Instant::now(), false));
        cx.notify();
    }

    pub fn on_hidden(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.shown = false;
        self.anim = None;
        self.popup = None;
        self._watch = None;
        self.row_menu = None;
        self.notice = None;
        self.result_rows.clear();
        let evicted = self.icons.prune_returning(48, |k| k.starts_with("app:"));
        super::tray_strip::retire(evicted, cx);
        cx.notify();
    }

    pub fn focus_field(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    fn relayout(&self, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let sz = self.desired_size();
        cx.defer(move |cx| super::panel::relayout_sized(super::panel::SEARCH, sz, cx));
    }

    fn load_empty_rows(&mut self, cx: &mut Context<Self>) {
        let show_recent = cx.try_global::<Settings>().is_none_or(|s| s.quick_search_recent);
        let work = cx.background_spawn(async move {
            let now = quick_search::now_secs();
            let history = quick_search::search_history();
            let recent = if show_recent { quick_search::recent_with_timestamps(6) } else { Vec::new() };
            let actions = quick_search::quick_system_action_items();
            build_empty_rows(history, recent, actions, now)
        });
        cx.spawn(async move |this, cx| {
            let rows = work.await;
            let _ = this.update(cx, |me, cx| {
                me.empty_rows = rows;
                if me.query.trim().is_empty() {
                    me.sel_ix = me.sel_ix.min(me.empty_rows.len().saturating_sub(1));
                    me.relayout(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_query_changed(&mut self, cx: &mut Context<Self>) {
        let q = self.input.read(cx).search_text().to_string();
        if q == self.query {
            return;
        }
        self.query = q.clone();
        self.row_menu = None;
        self.notice = None;
        self.pending = None;
        self.generation += 1;
        self.selection = Selection::First;
        self.sel_ix = 0;
        self.reveal = true;
        self.best_is_file = quick_search::best_is_a_file(&q);
        if !search::wants_files(&q) {
            self._search = None;
            self._files = None;
            self.local.clear();
            self.files.clear();
            self.result_rows.clear();
            self.files_state = Files::Idle;
            self.load_empty_rows(cx);
            self.relayout(cx);
            cx.notify();
            return;
        }
        self.run_local(cx);
        self.request_files(cx);
        cx.notify();
    }

    fn run_local(&mut self, cx: &mut Context<Self>) {
        let generation = self.generation;
        let query = self.query.clone();
        let s = cx.global::<Settings>();
        let (engine, bookmarks) = (s.web_search, s.quick_search_bookmarks);
        let exclude = self.hwnd;
        let work = cx.background_spawn(async move {
            let mut items = quick_search::inline_utility_items(&query);
            items.extend(quick_search::inline_smart_items(&query, exclude));
            items.extend(quick_search::search_start(&query, engine, bookmarks, &[]));
            items
        });
        self._search = Some(cx.spawn(async move |this, cx| {
            let local = work.await;
            let _ = this.update(cx, |me, cx| {
                if me.generation != generation {
                    return;
                }
                me.local = local;
                me.local_for = generation;
                me.rebuild_results();
                me.relayout(cx);
                cx.notify();
                me.run_pending(cx);
            });
        }));
    }

    fn request_files(&mut self, cx: &mut Context<Self>) {
        let id = search_pipe::next_id();
        self.files_req = id;
        if self.files_state != Files::Starting {
            self.files_state = Files::Pending;
        }
        let req = search_pipe::Request { id, query: self.query.clone() };
        let ask = cx.background_spawn(async move { search_pipe::ask(&req) });
        self._files = Some(cx.spawn(async move |this, cx| {
            let sent = ask.await;
            let waiting = this.update(cx, |me, cx| {
                if me.files_req != id {
                    return false;
                }
                if sent {
                    me.files_state = Files::Pending;
                    return true;
                }
                if me.files_state != Files::Starting {
                    let now = Instant::now();
                    if me.auto_started.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(60)) {
                        me.auto_started = Some(now);
                        me.start_main(cx);
                        return false;
                    }
                    me.files_state = Files::NoMain;
                }
                me.rebuild_results();
                me.relayout(cx);
                cx.notify();
                me.run_pending(cx);
                false
            });
            if !matches!(waiting, Ok(true)) {
                return;
            }
            cx.background_executor().timer(FILES_PATIENCE).await;
            let _ = this.update(cx, |me, cx| {
                if me.files_req == id && me.files_state == Files::Pending {
                    me.files_state = Files::Silent;
                    me.rebuild_results();
                    me.relayout(cx);
                    cx.notify();
                    me.run_pending(cx);
                }
            });
        }));
    }

    pub fn files_arrived(&mut self, reply: Reply, cx: &mut Context<Self>) {
        if reply.id != self.files_req || !self.shown {
            return;
        }
        self.files = reply.hits.iter().map(search::item_of).collect();
        self.files_state = Files::Done(reply.index);
        self.rebuild_results();
        self.relayout(cx);
        cx.notify();
        self.run_pending(cx);
    }

    fn rebuild_results(&mut self) {
        let entries = search::entries(&self.query, &self.local, &self.files, self.files_state);
        self.sel_ix = self.selection.index(&entries);
        self.result_rows = entries
            .into_iter()
            .take(14)
            .map(row_for_entry)
            .collect();
        self.sel_ix = self.sel_ix.min(self.result_rows.len().saturating_sub(1));
    }

    fn must_wait(&self) -> bool {
        if self.query.trim().is_empty() {
            return false;
        }
        let entries: Vec<Entry> = self.result_rows.iter().map(|r| r.entry.clone()).collect();
        self.local_for != self.generation || search::enter_must_wait(&self.selection, &entries, self.files_state, self.best_is_file)
    }

    fn run_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_some() && !self.must_wait() {
            let how = self.pending.take().unwrap_or(How::Open);
            self.activate_selected(how, None, cx);
        }
    }

    fn start_main(&mut self, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        super::actions::start_main_in_background();
        self.files_state = Files::Starting;
        self.rebuild_results();
        self._starter = Some(cx.spawn(async move |this, cx| {
            for _ in 0..MAIN_WAIT_TRIES {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let up = cx.background_executor().spawn(async { search_pipe::main_is_running() }).await;
                if up {
                    let _ = this.update(cx, |me, cx| {
                        if me.shown && !me.query.trim().is_empty() {
                            me.request_files(cx);
                            cx.notify();
                        }
                    });
                    return;
                }
            }
            let _ = this.update(cx, |me, cx| {
                if me.files_state == Files::Starting {
                    me.files_state = Files::NoMain;
                    me.rebuild_results();
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.closing = true;
        cx.defer(|cx| super::panel::close(CloseCause::Chosen, cx));
    }

    fn let_it_come_forward() {
        rf_win::look::win::allow_any_foreground();
    }

    fn open_in_shell(path: PathBuf) {
        Self::let_it_come_forward();
        std::thread::spawn(move || {
            super::panel_parts::open_now("dock search: could not open item", move || rf_win::shell::open(&path));
        });
    }

    fn show_location(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        Self::let_it_come_forward();
        super::actions::run_rustyfiles(super::actions::show_in_folder_args(&path));
        self.finish(cx);
    }

    fn run_then_close(&mut self, label: String, job: impl FnOnce() -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        Self::let_it_come_forward();
        self.closing = true;
        self.notice = None;
        let work = cx.background_spawn(async move { job() });
        let timer = cx.background_executor().timer(OUTCOME_WAIT);
        cx.spawn(async move |this, cx| {
            let result = match select(work, timer).await {
                Either::Left((r, _)) => Some(r),
                Either::Right((_, w)) => {
                    w.detach();
                    None
                }
            };
            let _ = this.update(cx, |me, cx| match result {
                Some(Err(e)) if !startapps::is_cancelled(&e) => {
                    log::warn!("dock search: {label}: {e:#}");
                    me.closing = false;
                    me.notice = Some(format!("Could not open {label}"));
                    me.relayout(cx);
                    cx.notify();
                }
                Some(Err(_)) => {
                    me.closing = false;
                    cx.notify();
                }
                _ => me.finish(cx),
            });
        })
        .detach();
        cx.notify();
    }

    fn activate_selected(&mut self, how: How, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        if !self.query.trim().is_empty() && self.must_wait() {
            self.pending = Some(how);
            return;
        }
        let Some(row) = self.active_rows().get(self.sel_ix).cloned() else { return };
        self.activate_entry(row.entry, how, window, cx);
    }

    fn activate_entry(&mut self, entry: Entry, how: How, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match entry {
            Entry::StartMain => self.start_main(cx),
            Entry::Item(item) => {
                if let Target::SearchHistory { query, .. } = &item.target {
                    let q = query.clone();
                    if let Some(win) = window {
                        self.input.update(cx, |s, cx| {
                            s.set_value(q, win, cx);
                            s.focus(win, cx);
                        });
                        self.on_query_changed(cx);
                    } else {
                        self.query = q;
                        self.on_query_changed(cx);
                    }
                    return;
                }
                let engine = cx.global::<Settings>().web_search;
                let query = self.query.clone();
                if !query.trim().is_empty() {
                    quick_search::remember_for(&query, &item);
                } else {
                    quick_search::remember(&item);
                }
                match (&item.target, how) {
                    (Target::App { id, name }, How::Admin) => {
                        let app = AppEntry { id: id.clone(), name: name.clone() };
                        self.run_then_close(name.clone(), move || startapps::launch_as_admin(&app), cx);
                    }
                    (Target::App { id, name }, How::ShowInFolder) => {
                        let app = AppEntry { id: id.clone(), name: name.clone() };
                        cx.spawn(async move |this, cx| {
                            let loc = cx.background_executor().spawn(async move { startapps::location(&app) }).await;
                            let _ = this.update(cx, |me, cx| match loc {
                                Some(p) => me.show_location(p, cx),
                                None => {
                                    me.notice = Some("This app has no folder to open".into());
                                    me.relayout(cx);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                    (Target::App { id, name }, How::Open) => {
                        let app = AppEntry { id: id.clone(), name: name.clone() };
                        self.run_then_close(name.clone(), move || startapps::launch(&app), cx);
                    }
                    (Target::Path { path, .. }, How::Admin) => {
                        let p = path.clone();
                        self.run_then_close(item.title.clone(), move || startapps::launch_file_as_admin(&p), cx);
                    }
                    (Target::Path { path, .. }, How::ShowInFolder) => self.show_location(path.clone(), cx),
                    (Target::Path { path, dir: true }, How::Open) => {
                        Self::let_it_come_forward();
                        super::actions::run_rustyfiles(vec![path.display().to_string()]);
                        self.finish(cx);
                    }
                    (Target::Path { path, dir: false }, How::Open) => {
                        Self::open_in_shell(path.clone());
                        self.finish(cx);
                    }
                    (Target::Url { url }, _) => {
                        Self::open_in_shell(PathBuf::from(url));
                        self.finish(cx);
                    }
                    (Target::Web { query }, _) => {
                        Self::open_in_shell(PathBuf::from(quick_search::web_url(engine, query)));
                        self.finish(cx);
                    }
                    (Target::Setting { launch, .. }, _) => {
                        let launch = launch.clone();
                        Self::let_it_come_forward();
                        std::thread::spawn(move || {
                            super::panel_parts::open_now("dock search: settings page", move || crate::settings_rows::open(&launch));
                        });
                        self.finish(cx);
                    }
                    (Target::Calc { result }, _) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(result.clone()));
                        self.finish(cx);
                    }
                    (Target::RecycleBin, _) => {
                        Self::let_it_come_forward();
                        super::actions::run_rustyfiles(vec!["shell:RecycleBinFolder".to_string()]);
                        self.finish(cx);
                    }
                    (Target::Timer { secs, label }, _) => {
                        if *secs == 0 {
                            super::hyperisland::stop_timer(cx);
                        } else {
                            super::hyperisland::start_timer(*secs, label.clone(), cx);
                        }
                        self.finish(cx);
                    }
                    (Target::SnippetAction { key, body }, _) => {
                        let k = key.clone();
                        let b = body.clone();
                        cx.background_executor()
                            .spawn(async move { quick_search::apply_snippet_action(&k, b.as_deref()) })
                            .detach();
                        self.finish(cx);
                    }
                    (Target::SystemCmd { action }, _) => {
                        Self::let_it_come_forward();
                        quick_search::run_system_action(*action, cx);
                        self.finish(cx);
                    }
                    (Target::Window { hwnd, .. }, _) => {
                        let h = *hwnd;
                        Self::let_it_come_forward();
                        std::thread::spawn(move || {
                            let _ = rf_win::cmdpal::focus_window(h);
                        });
                        self.finish(cx);
                    }
                    _ => {}
                }
            }
        }
    }

    fn remove_row_at(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.active_rows().get(ix).cloned() else { return };
        if let Entry::Item(item) = &row.entry {
            match &item.target {
                Target::SearchHistory { query, .. } => quick_search::remove_history_query(query),
                _ if row.removable_recent => quick_search::forget(Some(&item.target.key())),
                _ => return,
            }
        }
        self.row_menu = None;
        if self.query.trim().is_empty() && ix < self.empty_rows.len() {
            self.empty_rows.remove(ix);
            self.sel_ix = self.sel_ix.min(self.empty_rows.len().saturating_sub(1));
            self.relayout(cx);
        }
        cx.notify();
    }

    fn clear_all_history(&mut self, cx: &mut Context<Self>) {
        quick_search::clear_search_history();
        self.row_menu = None;
        self.load_empty_rows(cx);
        cx.notify();
    }

    fn open_row_menu(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(row) = self.active_rows().get(ix).cloned() else { return };
        let Entry::Item(item) = row.entry else { return };
        let actions = actions_for_row(&item, row.removable_history || row.removable_recent);
        if actions.is_empty() {
            return;
        }
        self.sel_ix = ix;
        self.row_menu = Some(RowMenu { row_ix: ix, item, actions });
        cx.notify();
    }

    fn run_menu_action(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.row_menu.take() else { return };
        match action {
            MenuAction::Open => self.activate_entry(Entry::Item(menu.item), How::Open, Some(window), cx),
            MenuAction::Admin => self.activate_entry(Entry::Item(menu.item), How::Admin, Some(window), cx),
            MenuAction::ShowInFolder => self.activate_entry(Entry::Item(menu.item), How::ShowInFolder, Some(window), cx),
            MenuAction::CopyPath => {
                if let Target::Path { path, .. } = &menu.item.target {
                    cx.write_to_clipboard(ClipboardItem::new_string(path.display().to_string()));
                    self.notice = Some("Path copied".into());
                    self.relayout(cx);
                }
            }
            MenuAction::CopyLink => {
                let engine = cx.global::<Settings>().web_search;
                let text = match &menu.item.target {
                    Target::Url { url } => Some(url.clone()),
                    Target::Web { query } => Some(quick_search::web_url(engine, query)),
                    _ => None,
                };
                if let Some(t) = text {
                    cx.write_to_clipboard(ClipboardItem::new_string(t));
                    self.notice = Some("Link copied".into());
                    self.relayout(cx);
                }
            }
            MenuAction::RemoveItem => self.remove_row_at(menu.row_ix, cx),
            MenuAction::ClearHistory => self.clear_all_history(cx),
        }
        cx.notify();
    }

    fn move_sel(&mut self, up: bool) {
        let n = self.active_rows().len();
        if n == 0 {
            return;
        }
        self.sel_ix = if up {
            if self.sel_ix == 0 { n - 1 } else { self.sel_ix - 1 }
        } else {
            (self.sel_ix + 1) % n
        };
        if !self.query.trim().is_empty() {
            let entries: Vec<Entry> = self.result_rows.iter().map(|r| r.entry.clone()).collect();
            self.selection = Selection::at(&entries, self.sel_ix);
        }
        self.reveal = true;
    }

    fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = ev.keystroke.key.as_str();
        let m = &ev.keystroke.modifiers;
        if key == "escape" {
            cx.stop_propagation();
            if self.row_menu.is_some() {
                self.row_menu = None;
                cx.notify();
            } else if !self.query.is_empty() {
                self.input.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.focus(window, cx);
                });
                self.on_query_changed(cx);
            } else {
                cx.defer(|cx| super::panel::close(CloseCause::Escape, cx));
            }
            return;
        }
        match key {
            "up" => {
                cx.stop_propagation();
                self.row_menu = None;
                self.move_sel(true);
                cx.notify();
            }
            "down" => {
                cx.stop_propagation();
                self.row_menu = None;
                self.move_sel(false);
                cx.notify();
            }
            "tab" if !m.control && !m.alt && !m.platform => {
                cx.stop_propagation();
                self.row_menu = None;
                self.move_sel(m.shift);
                cx.notify();
            }
            "enter" => {
                cx.stop_propagation();
                self.row_menu = None;
                let how = match (m.control, m.shift) {
                    (true, true) => How::Admin,
                    (true, false) => How::ShowInFolder,
                    _ => How::Open,
                };
                self.activate_selected(how, Some(window), cx);
            }
            "delete" if m.shift => {
                if self.active_rows().get(self.sel_ix).is_some_and(|r| r.removable_history || r.removable_recent) {
                    cx.stop_propagation();
                    let ix = self.sel_ix;
                    self.remove_row_at(ix, cx);
                }
            }
            "menu" | "apps" => {
                cx.stop_propagation();
                let ix = self.sel_ix;
                self.open_row_menu(ix, cx);
            }
            "f10" if m.shift => {
                cx.stop_propagation();
                let ix = self.sel_ix;
                self.open_row_menu(ix, cx);
            }
            _ => {}
        }
    }

    fn icon_px(&self, logical: f32) -> u32 {
        (logical * self.icon_scale.max(1.0)).ceil() as u32
    }

    fn load_icon(&mut self, key: String, src: IconSource, fallback: L, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        let px_size = self.icon_px(ICON_SIZE);
        let key = format!("{key}@{px_size}{}", if self.icon_dark { "" } else { "-light" });
        if let Some(img) = self.icons.get(&key) {
            return gpui::img(img).size(px(ICON_SIZE)).object_fit(ObjectFit::Contain).into_any_element();
        }
        if self.icons.start_loading(&key, Instant::now()) {
            let k = key.clone();
            cx.spawn(async move |this, cx| {
                let srcs = vec![src];
                let bgra = cx.background_executor().spawn(async move { icons::load_bgra(&srcs, px_size) }).await;
                let retry = this.update(cx, |me, cx| {
                    let retry = me.icons.finish(&k, bgra.and_then(icons::to_image), Instant::now());
                    cx.notify();
                    retry
                });
                if matches!(retry, Ok(true)) {
                    cx.background_executor().timer(icons::RETRY_AFTER).await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            })
            .detach();
        }
        div()
            .size(px(ICON_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .child(Icon::new(fallback).size(px(20.)).text_color(pal.text_secondary().hsla()))
            .into_any_element()
    }

    fn row_icon(&mut self, entry: &Entry, pal: Palette, cx: &mut Context<Self>) -> AnyElement {
        match entry {
            Entry::StartMain => div()
                .size(px(ICON_SIZE))
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(L::FolderSearch).size(px(20.)).text_color(pal.text_secondary().hsla()))
                .into_any_element(),
            Entry::Item(item) => match &item.target {
                Target::App { id, .. } => self.load_icon(format!("app:{id}"), IconSource::Packaged(id.clone()), L::AppWindow, pal, cx),
                Target::Path { path, dir } => {
                    let fb = if *dir { L::Folder } else { L::File };
                    self.load_icon(format!("path:{}", path.to_string_lossy().to_lowercase()), IconSource::File(path.clone()), fb, pal, cx)
                }
                Target::Window { exe: Some(path), .. } => {
                    self.load_icon(format!("path:{}", path.to_string_lossy().to_lowercase()), IconSource::File(path.clone()), L::AppWindow, pal, cx)
                }
                other => {
                    let glyph = match other {
                        Target::SearchHistory { .. } => L::Clock,
                        Target::Url { .. } => L::Globe,
                        Target::Web { .. } => L::Search,
                        Target::Setting { .. } => L::Settings,
                        Target::Calc { .. } => L::Copy,
                        Target::RecycleBin => L::Trash,
                        Target::SystemCmd { action } => quick_search::system_action_icon(*action),
                        Target::Timer { .. } => L::Clock,
                        Target::SnippetAction { .. } => L::FileText,
                        Target::Window { .. } => L::AppWindow,
                        Target::ShellCmd { .. } => L::Terminal,
                        _ => L::Sparkles,
                    };
                    div()
                        .size(px(ICON_SIZE))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(Icon::new(glyph).size(px(20.)).text_color(pal.text_secondary().hsla()))
                        .into_any_element()
                }
            },
        }
    }
}

pub fn on_files_reply(line: &str, cx: &mut App) {
    let Some(reply) = search_pipe::decode_reply(line) else { return };
    if let Some(view) = super::panel::search_view(cx) {
        view.update(cx, |v, cx| v.files_arrived(reply, cx));
    }
}

fn panel_height_for(rows: usize, has_notice: bool) -> f32 {
    let visible = rows.clamp(1, 7) as f32;
    let list_h = visible * ROW_H + (visible - 1.0).max(0.0) * LIST_GAP + 6.0;
    let notice_h = if has_notice { 24.0 } else { 0.0 };
    (OUTER_PAD * 2.0 + list_h + 10.0 + COMPOSER_H + notice_h).clamp(MIN_HEIGHT, MAX_HEIGHT)
}

fn primary_button_label(entry: Option<&Entry>) -> &'static str {
    match entry {
        Some(Entry::StartMain) => "Start",
        Some(Entry::Item(item)) => match &item.target {
            Target::SearchHistory { .. } => "Search",
            Target::Web { .. } => "Search",
            Target::Calc { .. } => "Copy",
            Target::SystemCmd { .. } | Target::ShellCmd { .. } | Target::Command { .. } => "Run",
            Target::Timer { .. } => "Start",
            Target::Window { .. } => "Switch",
            _ => "Open",
        },
        None => "Open",
    }
}

fn actions_for_row(item: &Item, removable: bool) -> Vec<MenuAction> {
    let mut out = vec![MenuAction::Open];
    match &item.target {
        Target::App { .. } => {
            out.push(MenuAction::Admin);
            out.push(MenuAction::ShowInFolder);
        }
        Target::Path { path, dir } => {
            if !dir && path.extension().and_then(|e| e.to_str()).is_some_and(|e| rf_win::dock::startpane::is_program_ext(&e.to_ascii_lowercase())) {
                out.push(MenuAction::Admin);
            }
            if path.parent().is_some() {
                out.push(MenuAction::ShowInFolder);
            }
            out.push(MenuAction::CopyPath);
        }
        Target::Url { .. } | Target::Web { .. } => out.push(MenuAction::CopyLink),
        _ => {}
    }
    if removable {
        out.push(MenuAction::RemoveItem);
    }
    if matches!(item.target, Target::SearchHistory { .. }) {
        out.push(MenuAction::ClearHistory);
    }
    out
}

fn menu_action_face(action: MenuAction) -> (L, &'static str) {
    match action {
        MenuAction::Open => (L::SquareArrowOutUpRight, "Open"),
        MenuAction::Admin => (L::ShieldCheck, "Run as administrator"),
        MenuAction::ShowInFolder => (L::FolderOpen, "Open file location"),
        MenuAction::CopyPath => (L::ClipboardCopy, "Copy path"),
        MenuAction::CopyLink => (L::Link, "Copy link"),
        MenuAction::RemoveItem => (L::X, "Remove from list"),
        MenuAction::ClearHistory => (L::Trash, "Clear search history"),
    }
}

fn row_for_entry(entry: Entry) -> DisplayRow {
    match entry {
        Entry::StartMain => DisplayRow {
            entry,
            subtitle: "Start rustyfiles to search files".into(),
            is_action: true,
            removable_history: false,
            removable_recent: false,
        },
        Entry::Item(item) => {
            let is_action = matches!(item.target, Target::SystemCmd { .. } | Target::Command { .. } | Target::ShellCmd { .. } | Target::Timer { .. });
            let kind = quick_search::target_kind_label(&item.target);
            let subtitle = if is_action {
                "Action".to_string()
            } else if item.detail.is_empty() {
                kind
            } else if matches!(item.target, Target::Path { .. }) {
                format!("{kind} · {}", item.detail)
            } else {
                item.detail.clone()
            };
            DisplayRow {
                entry: Entry::Item(item),
                subtitle,
                is_action,
                removable_history: false,
                removable_recent: false,
            }
        }
    }
}

fn build_empty_rows(
    history: Vec<quick_search::SearchHistoryEntry>,
    recent: Vec<(u64, Item)>,
    actions: Vec<Item>,
    now: u64,
) -> Vec<DisplayRow> {
    let mut rows = Vec::new();
    for h in history.into_iter().take(4) {
        let age = quick_search::format_relative_age(h.last, now);
        rows.push(DisplayRow {
            entry: Entry::Item(Item {
                title: h.query.clone(),
                detail: String::new(),
                target: Target::SearchHistory { query: h.query, last: h.last },
                section: Section::History,
                score: 0,
            }),
            subtitle: format!("{age} · Search"),
            is_action: false,
            removable_history: true,
            removable_recent: false,
        });
    }
    let recent_cap = if rows.is_empty() { 6 } else { 4 };
    for (last, item) in recent.into_iter().take(recent_cap) {
        let age = quick_search::format_relative_age(last, now);
        let kind = quick_search::target_kind_label(&item.target);
        rows.push(DisplayRow {
            entry: Entry::Item(item),
            subtitle: format!("{age} · {kind}"),
            is_action: false,
            removable_history: false,
            removable_recent: true,
        });
    }
    let action_cap = if rows.len() < 4 { 3 } else { 2 };
    for item in actions.into_iter().take(action_cap) {
        rows.push(DisplayRow {
            entry: Entry::Item(item),
            subtitle: "New · Action".to_string(),
            is_action: true,
            removable_history: false,
            removable_recent: false,
        });
    }
    rows
}

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown {
            return div().size_full().into_any_element();
        }
        let Env { scale, dark: system_dark, .. } = *cx.global::<Env>();
        if (scale - self.icon_scale).abs() > 0.001 || system_dark != self.icon_dark {
            self.icon_scale = scale;
            self.icon_dark = system_dark;
            let evicted = self.icons.clear_returning();
            super::tray_strip::retire(evicted, cx);
        }
        let pal = super::panel::palette(cx);
        let look = Look::of(pal);
        let dark = look.dark;
        let plain = self.popup.as_ref().is_none_or(|g| g.fallback());
        let fill = glass_watch::dock_panel_fill(dark, plain);
        let frame = match self.anim {
            Some((t, opening)) => geo::frame(t.elapsed().as_millis() as u32, opening, crate::settings::animations()),
            None => geo::Frame { opacity: 1.0, drop_px: 0.0, done: true },
        };
        if !frame.done {
            window.request_animation_frame();
        }

        let text = pal.text().hsla();
        let secondary = pal.text_secondary().hsla();
        let hover_bg = if dark { hsla(0., 0., 1., 0.07) } else { hsla(0., 0., 1., 0.45) };
        let selected_bg = if dark { hsla(0., 0., 1., 0.13) } else { hsla(0., 0., 1., 0.88) };
        let selected_border = if dark { hsla(0., 0., 1., 0.14) } else { hsla(0., 0., 0., 0.06) };
        let composer_bg = if dark { hsla(228. / 360., 0.18, 0.14, 0.86) } else { hsla(0., 0., 1., 0.94) };
        let composer_border = if dark { hsla(0., 0., 1., 0.12) } else { hsla(0., 0., 0., 0.08) };
        let accent = look.accent;
        let on_accent = look.on_accent;
        let searching = !self.query.trim().is_empty();
        let rows: Vec<DisplayRow> = self.active_rows().to_vec();
        let has_history = !searching && rows.iter().any(|r| r.removable_history);
        let sel_ix = self.sel_ix.min(rows.len().saturating_sub(1));
        if std::mem::take(&mut self.reveal) && !rows.is_empty() {
            self.scroll.scroll_to_item(sel_ix);
        }
        let primary_label = primary_button_label(rows.get(sel_ix).map(|r| &r.entry));
        let has_primary = !rows.is_empty();

        let mut list = v_flex().id("dock-search-list").flex_1().min_h_0().w_full().gap(px(LIST_GAP)).overflow_y_scroll().track_scroll(&self.scroll);
        if rows.is_empty() {
            list = list.child(
                div()
                    .h(px(ROW_H))
                    .px(px(12.))
                    .flex()
                    .items_center()
                    .text_size(px(13.))
                    .text_color(secondary)
                    .child(if searching { "No matching results" } else { "Type to search apps, files, settings, or actions" }),
            );
        } else {
            for (ix, row) in rows.iter().enumerate() {
                let sel = ix == sel_ix;
                let title: SharedString = match &row.entry {
                    Entry::StartMain => "Start rustyfiles for file search".into(),
                    Entry::Item(item) => match &item.target {
                        Target::Web { query } => format!("Search web for \"{query}\"").into(),
                        _ => item.title.clone().into(),
                    },
                };
                let icon_el = self.row_icon(&row.entry, pal, cx);
                let is_action = row.is_action;
                let removable = row.removable_history || row.removable_recent;
                let subtitle = row.subtitle.clone();
                let btn_hover = if dark { hsla(0., 0., 1., 0.14) } else { hsla(0., 0., 0., 0.07) };

                let sub_el: AnyElement = if is_action {
                    let prefix = subtitle.strip_suffix("Action").unwrap_or("");
                    h_flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(11.5))
                        .text_color(secondary)
                        .when(!prefix.is_empty(), |d| d.child(prefix.to_string()))
                        .child(
                            div()
                                .size(px(13.))
                                .rounded(px(3.))
                                .bg(accent)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(L::Sparkles).size(px(9.)).text_color(on_accent)),
                        )
                        .child(div().text_color(accent).font_weight(FontWeight::MEDIUM).child("Action"))
                        .into_any_element()
                } else {
                    div().text_size(px(11.5)).text_color(secondary).truncate().child(subtitle).into_any_element()
                };

                list = list.child(
                    rf_ui::a11y::option(h_flex().id(("dsearch-row", ix)), title.clone(), sel)
                        .group("ds-row")
                        .relative()
                        .w_full()
                        .h(px(ROW_H))
                        .flex_shrink_0()
                        .px(px(12.))
                        .gap(px(12.))
                        .items_center()
                        .rounded(px(10.))
                        .cursor_pointer()
                        .border_1()
                        .border_color(if sel { selected_border } else { transparent_black() })
                        .when(sel, |d| {
                            d.bg(selected_bg).child(
                                div()
                                    .absolute()
                                    .left(px(3.))
                                    .top(px(16.))
                                    .w(px(3.))
                                    .h(px(20.))
                                    .rounded_full()
                                    .bg(accent),
                            )
                        })
                        .when(!sel, |d| d.hover(move |s| s.bg(hover_bg)))
                        .child(icon_el)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(
                                    div()
                                        .text_size(px(13.))
                                        .font_weight(if sel { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                                        .text_color(text)
                                        .truncate()
                                        .child(title),
                                )
                                .child(sub_el),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .items_center()
                                .gap(px(4.))
                                .when(!sel, |d| d.opacity(0.0).group_hover("ds-row", |s| s.opacity(1.0)))
                                .when(removable, |d| {
                                    d.child(
                                        rf_ui::a11y::button(div().id(("ds-rm", ix)), "Remove")
                                            .size(px(26.))
                                            .rounded(px(6.))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(btn_hover))
                                            .child(Icon::new(L::X).size(px(13.)).text_color(secondary))
                                            .tooltip(|_, cx| rf_ui::tooltip::label("Remove", cx))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.remove_row_at(ix, cx);
                                            })),
                                    )
                                })
                                .child(
                                    rf_ui::a11y::button(div().id(("ds-more", ix)), "More options")
                                        .size(px(26.))
                                        .rounded(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(btn_hover))
                                        .child(Icon::new(L::Ellipsis).size(px(14.)).text_color(secondary))
                                        .tooltip(|_, cx| rf_ui::tooltip::label("More options", cx))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.open_row_menu(ix, cx);
                                        })),
                                )
                                .child(
                                    rf_ui::a11y::button(div().id(("ds-open", ix)), "Open")
                                        .size(px(26.))
                                        .rounded(px(6.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(btn_hover))
                                        .child(Icon::new(L::SquareArrowOutUpRight).size(px(14.)).text_color(secondary))
                                        .tooltip(|_, cx| rf_ui::tooltip::label("Open", cx))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.sel_ix = ix;
                                            let m = ev.modifiers();
                                            let how = match (m.control, m.shift) {
                                                (true, true) => How::Admin,
                                                (true, false) => How::ShowInFolder,
                                                _ => How::Open,
                                            };
                                            this.activate_selected(how, Some(window), cx);
                                        })),
                                ),
                        )
                        .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_row_menu(ix, cx);
                        }))
                        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                            this.sel_ix = ix;
                            this.row_menu = None;
                            let m = ev.modifiers();
                            let how = match (m.control, m.shift) {
                                (true, true) => How::Admin,
                                (true, false) => How::ShowInFolder,
                                _ => How::Open,
                            };
                            this.activate_selected(how, Some(window), cx);
                        })),
                );
            }
        }

        let composer = v_flex()
            .w_full()
            .h(px(COMPOSER_H))
            .flex_shrink_0()
            .px(px(14.))
            .pt(px(10.))
            .pb(px(10.))
            .justify_between()
            .rounded(px(14.))
            .bg(composer_bg)
            .border_1()
            .border_color(composer_border)
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.))
                            .child(
                                crate::text_menu::input(&self.input)
                                    .appearance(false)
                                    .font_family(crate::dock::host::dock_input_font(cx)),
                            ),
                    )
                    .when(!self.query.is_empty(), |d| {
                        d.child(
                            rf_ui::a11y::button(div().id("ds-clear-input"), "Clear")
                                .size(px(22.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_bg))
                                .child(Icon::new(L::X).size(px(13.)).text_color(secondary))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.input.update(cx, |s, cx| {
                                        s.set_value("", window, cx);
                                        s.focus(window, cx);
                                    });
                                    this.on_query_changed(cx);
                                })),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .child(if has_history {
                        rf_ui::a11y::button(div().id("ds-clear-hist"), "Clear history")
                            .px(px(8.))
                            .py(px(3.))
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .text_color(secondary)
                            .hover(move |s| s.bg(hover_bg).text_color(text))
                            .child("Clear history")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.clear_all_history(cx);
                                this.focus_field(window, cx);
                            }))
                            .into_any_element()
                    } else if self.files_state == Files::Pending && searching {
                        div().text_size(px(11.5)).text_color(secondary).child("Searching files…").into_any_element()
                    } else {
                        div().into_any_element()
                    })
                    .when(has_primary, |d| {
                        let hover_accent = accent.opacity(0.9);
                        d.child(
                            rf_ui::a11y::button(div().id("ds-primary-btn"), primary_label)
                                .h(px(30.))
                                .px(px(16.))
                                .rounded(px(8.))
                                .bg(accent)
                                .text_color(on_accent)
                                .text_size(px(13.))
                                .font_weight(FontWeight::MEDIUM)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover_accent))
                                .child(primary_label)
                                .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                                    let m = ev.modifiers();
                                    let how = match (m.control, m.shift) {
                                        (true, true) => How::Admin,
                                        (true, false) => How::ShowInFolder,
                                        _ => How::Open,
                                    };
                                    this.activate_selected(how, Some(window), cx);
                                })),
                        )
                    }),
            );

        let menu_overlay = self.row_menu.as_ref().map(|menu| {
            let menu_bg = if dark { hsla(228. / 360., 0.16, 0.15, 0.97) } else { hsla(0., 0., 1., 0.97) };
            let menu_border = if dark { hsla(0., 0., 1., 0.14) } else { hsla(0., 0., 0., 0.1) };
            let mut box_el = v_flex()
                .w(px(210.))
                .p(px(5.))
                .gap(px(2.))
                .rounded(px(10.))
                .bg(menu_bg)
                .border_1()
                .border_color(menu_border)
                .shadow_lg();
            for (i, &act) in menu.actions.iter().enumerate() {
                let (glyph, label) = menu_action_face(act);
                box_el = box_el.child(
                    rf_ui::a11y::button(h_flex().id(("ds-menu-act", i)), label)
                        .h(px(30.))
                        .px(px(10.))
                        .gap(px(8.))
                        .items_center()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .child(Icon::new(glyph).size(icon::SM).text_color(secondary))
                        .child(div().text_size(px(12.5)).text_color(text).child(label))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.run_menu_action(act, window, cx);
                        })),
                );
            }
            div()
                .id("ds-menu-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_end()
                .pr(px(18.))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.row_menu = None;
                    cx.notify();
                }))
                .child(box_el)
        });

        let font = super::host::dock_font(cx);
        let notice = self.notice.clone();

        div()
            .id("dock-search-panel")
            .relative()
            .size_full()
            .bg(fill)
            .text_color(text)
            .when_some(font, |d, f| d.font_family(f))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.focus_field(window, cx)))
            .child(
                v_flex()
                    .size_full()
                    .p(px(OUTER_PAD))
                    .gap(px(10.))
                    .opacity(frame.opacity)
                    .mt(px(frame.drop_px))
                    .child(list)
                    .when_some(notice, |d, msg| {
                        d.child(div().px(px(6.)).text_size(px(11.5)).text_color(secondary).truncate().child(msg))
                    })
                    .child(composer),
            )
            .children(menu_overlay)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{Entry, Item, MAX_HEIGHT, MIN_HEIGHT, Section, Target, build_empty_rows, panel_height_for, primary_button_label};
    use crate::quick_search;

    #[test]
    fn empty_rows_include_history_recent_and_actions_in_order() {
        let now = 100_000;
        let history = vec![quick_search::SearchHistoryEntry { query: "italy".into(), last: now - 1500, count: 1 }];
        let recent = vec![(
            now - 14_400,
            Item {
                title: "Photos".into(),
                detail: String::new(),
                target: Target::App { id: "photos".into(), name: "Photos".into() },
                section: Section::Recent,
                score: 0,
            },
        )];
        let actions = vec![Item {
            title: "Lock".into(),
            detail: "Action".into(),
            target: Target::SystemCmd { action: rf_core::cmdpal::SystemAction::Lock },
            section: Section::System,
            score: 0,
        }];
        let rows = build_empty_rows(history, recent, actions, now);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].removable_history);
        assert_eq!(rows[0].subtitle, "25 minutes ago · Search");
        assert!(rows[1].removable_recent);
        assert_eq!(rows[1].subtitle, "4 hours ago · App");
        assert!(rows[2].is_action);
        assert_eq!(rows[2].subtitle, "New · Action");
    }

    #[test]
    fn panel_height_clamps_within_bounds() {
        assert_eq!(panel_height_for(0, false), MIN_HEIGHT);
        let mid = panel_height_for(5, false);
        assert!(mid > MIN_HEIGHT && mid < MAX_HEIGHT);
        assert_eq!(panel_height_for(7, false), panel_height_for(20, false));
        assert!(panel_height_for(20, false) <= MAX_HEIGHT);
        assert_eq!(panel_height_for(20, true), MAX_HEIGHT);
    }

    #[test]
    fn primary_label_matches_selected_target() {
        let hist = Entry::Item(Item {
            title: "notes".into(),
            detail: String::new(),
            target: Target::SearchHistory { query: "notes".into(), last: 0 },
            section: Section::History,
            score: 0,
        });
        let calc = Entry::Item(Item {
            title: "42".into(),
            detail: String::new(),
            target: Target::Calc { result: "42".into() },
            section: Section::Calc,
            score: 0,
        });
        let app = Entry::Item(Item {
            title: "Photos".into(),
            detail: String::new(),
            target: Target::App { id: "p".into(), name: "Photos".into() },
            section: Section::Apps,
            score: 0,
        });
        assert_eq!(primary_button_label(Some(&hist)), "Search");
        assert_eq!(primary_button_label(Some(&calc)), "Copy");
        assert_eq!(primary_button_label(Some(&app)), "Open");
    }
}
