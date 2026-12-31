//! The switcher's window: a centred glass panel with one card per window. The positions of every card come from
//! `rf_win::switcher::layout` (one source for what GPUI draws and for where DWM draws the live pictures); what each key and click
//! does is `rf_win::switcher::session`. This file draws and forwards.
//!
//! THE PICTURES. DWM draws a live picture on top of everything in the window's client area, so a card is: a box for the picture (a
//! plain wash behind it, which shows at the sides when the window is not as wide as the box), and under it the app's small icon and
//! the title. A minimized window, a suspended app, or one DWM refuses has no live picture: its box shows the app's icon large.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rf_ui::IconName as L;
use rf_ui::input::{InputEvent, InputState};
use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::panel as geo;
use rf_win::dock::winmove::Screen;
use rf_win::switcher::chord::{Chord, Effect};
use rf_win::switcher::layout::Layout;
use rf_win::switcher::session::{Session, Step};
use rf_win::switcher::thumbs::{Dwm, Picture, ThumbSet};
use rf_win::switcher::watch;

use super::plate::Plate;
use super::{Closing, keys};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

thread_local! {
    /// The icons already drawn once, kept between two openings so that the next one does not wait for the shell again. A few dozen
    /// small bitmaps: memory only, no window, thread or timer. Emptied by [`forget_icons`].
    static ICONS: RefCell<HashMap<String, Arc<RenderImage>>> = RefCell::new(HashMap::new());
}

/// Most icons kept between openings; past this the cache starts over (a machine with this many apps open is not the common case).
const ICON_CACHE_MAX: usize = 96;

/// Lets go of the icons kept between openings.
pub fn forget_icons() {
    ICONS.with(|c| c.borrow_mut().clear());
}

fn cached_icon(key: &str) -> Option<Arc<RenderImage>> {
    ICONS.with(|c| c.borrow().get(key).cloned())
}

fn remember_icon(key: String, img: Arc<RenderImage>) {
    ICONS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= ICON_CACHE_MAX {
            c.clear();
        }
        c.insert(key, img);
    });
}

/// The picture GPUI draws from the shell's bitmap (straight BGRA, as the dock's icons are).
fn to_image(b: rf_win::thumbs::Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// Drag payload when dragging a Task View window card onto a Virtual Desktop pill.
#[derive(Clone)]
struct DragCard {
    hwnd: isize,
    title: SharedString,
    dark: bool,
}

struct DragCardBadge {
    title: SharedString,
    dark: bool,
}

impl Render for DragCardBadge {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        div()
            .px_3()
            .py_1p5()
            .rounded(px(8.))
            .bg(with_alpha(theme.accent, 0.92))
            .border_1()
            .border_color(gpui::white())
            .text_xs()
            .text_color(gpui::white())
            .max_w(px(200.))
            .truncate()
            .child(self.title.clone())
    }
}

/// Drag payload when dragging a Mission Control workspace card horizontally to reorder desktops.
#[derive(Clone)]
struct DragDesktop {
    index: usize,
    name: SharedString,
    dark: bool,
}

struct DragDesktopBadge {
    name: SharedString,
    dark: bool,
}

impl Render for DragDesktopBadge {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        div()
            .px_3()
            .py_1p5()
            .rounded(px(8.))
            .bg(with_alpha(theme.accent, 0.90))
            .border_1()
            .border_color(gpui::white())
            .text_xs()
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(gpui::white())
            .max_w(px(160.))
            .truncate()
            .child(self.name.clone())
    }
}

/// Logical height reserved below the cards for the Mission Control Virtual Desktops preview strip.
pub(super) const DESKTOP_STRIP_H: f32 = 116.0;
const DESKTOP_STRIP_MIN_W: f32 = 480.0;

/// Extends `plan.window` vertically (and widens if needed for the visual workspace cards) to host
/// the Mission Control Desktop Strip while keeping single-card grids centered horizontally. Pure.
pub(super) fn extend_window_for_strip(plan: &mut Layout, work: rf_win::dock::Rect, desktop_count: usize) {
    let strip_px = (DESKTOP_STRIP_H * plan.scale).round() as i32;
    let cards_w = desktop_count.max(1) as f32 * 162.0 + 132.0;
    let min_w = (cards_w.max(DESKTOP_STRIP_MIN_W) * plan.scale).round() as i32;
    plan.extend_for_strip(min_w, strip_px, work);
}

/// How often an open switcher looks at the foreground and the mouse (the same as the dock's panels).
const WATCH_EVERY: std::time::Duration = std::time::Duration::from_millis(50);
/// The longest the switcher waits cloaked for its glass, and how often it looks. After that it comes up with its plain fill.
const REVEAL_WAIT: Duration = Duration::from_millis(200);
const REVEAL_LOOK: Duration = Duration::from_millis(4);
/// How long the glass gets to draw the mark on the chosen card.
const LENS_DRAWN: Duration = Duration::from_millis(12);

/// Whether the switcher waits on for its glass.
fn waits_for_glass(starting: bool, waited: Duration) -> bool {
    starting && waited < REVEAL_WAIT
}

pub struct SwitcherView {
    hwnd: isize,
    wid: WindowId,
    window_handle: AnyWindowHandle,
    session: Session,
    layout: Layout,
    /// The work area of the monitor the switcher is on: the cards are laid out in it again when a window is closed from here.
    work: rf_win::dock::Rect,
    /// The chord for the keys this window itself receives (the switcher opened by a command has no Alt held: `Sticky`).
    chord: Chord,
    dark: bool,
    /// The window that was in front when the switcher opened.
    previous: isize,
    /// What each card shows, once the pictures are registered (before: `None`, a plain box).
    pictures: Vec<Option<Picture>>,
    thumbs: Option<ThumbSet<Dwm>>,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    /// The look at the foreground and the mouse every 50 ms while the switcher is open (it ends with the window).
    _guard: Option<Task<()>>,
    /// The window stands there cloaked and waits for its glass (`reveal_when_drawn`). It is drawn as if the glass were there already: a
    /// cloaked window is not drawn again, so this first drawing is the one that comes on the screen.
    opening: bool,
    _reveal: Option<Task<()>>,
    /// The keys come from the host's keyboard hook: only a click outside puts the window away on its own.
    hooked: bool,
    /// While a target window is being moved on a background thread, ignore transient deactivation until this deadline.
    moving_until: Option<Instant>,
    /// The side, in px, the icons are asked for (part of their key: another monitor's scale is another bitmap).
    icon_px: u32,
    icons: HashMap<String, Arc<RenderImage>>,
    _tasks: Vec<Task<()>>,
    focus: FocusHandle,
    /// The window has been the active one at least once (losing the activation closes it only after that).
    been_active: bool,
    /// Settings › Dock › "Alt+Tab: the mouse chooses a card" (`dock_switcher_hover_selects`), read when the switcher opens.
    hover_selects: bool,
    /// Settings › Dock › "Alt+Tab: glass background" (`dock_switcher_glass`), read when the switcher opens (issue 1874). Off, no
    /// glass is started at all and the panel paints its own solid fill, fully opaque.
    glass: bool,
    /// Where the pointer rested (screen px) when the switcher opened or when a key last moved the selection, and whether it has
    /// gone away from there since. With `hover_selects` a card is chosen by hovering only once the pointer has really gone
    /// somewhere: Windows tells a window that appears under a still pointer that the mouse moved over it (issue 431), and a hand
    /// resting on the mouse moves it a pixel or two; neither is a choice. Each step by a key starts the measure anew.
    pointer_rest: Option<(i32, i32)>,
    pointer_free: bool,
    /// The mark of the selected card where there is no glass; with glass it is the engine's lens (see `mark`).
    plate: Option<Plate>,
    /// The lens has been put on a card once: from then on it slides.
    lens_placed: bool,
    /// The card the ring is on and since when: it fades in on a card while the lens arrives.
    ring: (isize, Instant),
    opened: Instant,
    /// Closing has been asked for; further keys and clicks do nothing.
    closing: bool,
    /// True for full-screen macOS / `hymission`-style Mission Control (`Win+Tab`); false for compact `Alt+Tab`.
    mission_control: bool,
    /// Task View / Mission Control mode: displays the interactive Virtual Desktops / Spaces bar.
    show_desktop_strip: bool,
    /// True when per-monitor filtering hid windows on other monitors.
    filtered_monitor: bool,
    /// Snapshot of virtual desktops for the Mission Control strip.
    desktops: Vec<rf_core::vdesktop::DesktopSummary>,
    /// Miniature proportional window layout previews per virtual desktop.
    desktop_previews: Vec<Vec<rf_win::vdesktop::DesktopPreviewTile>>,
    /// Active inline rename editor for a desktop card: `(desktop_index, input_state, sub)`.
    renaming_desktop: Option<(usize, Entity<InputState>, gpui::Subscription)>,
    _subs: Vec<gpui::Subscription>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardMenuRow {
    MoveToMonitor { number: u32, primary: bool, current: bool },
    Separator,
    CloseWindow,
}

/// Builds the card context menu items: when 2+ monitors are connected, lists them in stable order with current/primary indicators;
/// with 1 monitor, omits move-to-monitor items.
fn card_menu_plan(screens: &[Screen], current_monitor: Option<isize>) -> Vec<CardMenuRow> {
    let mut rows = Vec::new();
    if screens.len() >= 2 {
        for s in screens {
            rows.push(CardMenuRow::MoveToMonitor {
                number: s.number,
                primary: s.primary,
                current: Some(s.handle) == current_monitor,
            });
        }
        rows.push(CardMenuRow::Separator);
    }
    rows.push(CardMenuRow::CloseWindow);
    rows
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuChordAction {
    /// Alt was released while the context menu is open: drop held mode and keep the switcher open in sticky mode.
    ReleaseToSticky,
    /// Escape was pressed while Alt was held with the context menu open: close the menu and drop held mode.
    CloseMenu,
    /// Ignore navigation/close chord effects while the context menu is open.
    Ignore,
}

fn effect_while_menu_open(effect: Effect) -> MenuChordAction {
    match effect {
        Effect::Choose => MenuChordAction::ReleaseToSticky,
        Effect::Cancel => MenuChordAction::CloseMenu,
        Effect::Open { .. } | Effect::Step { .. } | Effect::Move(_) | Effect::Close => MenuChordAction::Ignore,
    }
}

/// Whether losing window activation should dismiss the switcher: only in non-hooked (command/sticky)
/// mode once the window has been active and is not held open by a context menu or in-flight move.
fn should_dismiss_on_deactivation(hooked: bool, been_active: bool, held_open: bool) -> bool {
    !hooked && been_active && !held_open
}

impl SwitcherView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: Session,
        layout: Layout,
        work: rf_win::dock::Rect,
        previous: isize,
        dark: bool,
        hooked: bool,
        mission_control: bool,
        show_desktop_strip: bool,
        filtered_monitor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chord = Chord::new();
        chord.open_by_command();
        // losing the activation (the user clicked another window, an app took the foreground) puts the switcher away, once it has
        // been the active window at least once
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.been_active = true;
            } else if should_dismiss_on_deactivation(this.hooked, this.been_active, this.hold_open(cx)) {
                this.finish(Closing::LostForeground, cx);
            }
        });
        // Alt+F4 while it is open cancels; the window is not destroyed by the system
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(|cx| super::close(Closing::Cancelled, cx));
            false
        });
        let count = session.items().len();
        let desktop_previews = if show_desktop_strip {
            let live: Vec<(isize, String)> = session.items().iter().map(|it| (it.hwnd, it.title.clone())).collect();
            rf_win::vdesktop::desktop_preview_tiles(&live)
        } else {
            Vec::new()
        };
        let icon_px = layout.large_icon().max(32) as u32;
        let window_handle = window.window_handle();
        SwitcherView {
            hwnd: crate::look::window::hwnd_of(window),
            wid: window_handle.window_id(),
            window_handle,
            session,
            layout,
            work,
            chord,
            dark,
            previous,
            pictures: vec![None; count],
            thumbs: None,
            popup: None,
            _watch: None,
            _guard: None,
            opening: PopupGlass::dock_panel_gets_glass() && cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_switcher_glass),
            _reveal: None,
            hooked,
            moving_until: None,
            icon_px,
            icons: HashMap::new(),
            _tasks: Vec::new(),
            focus: cx.focus_handle(),
            been_active: false,
            closing: false,
            hover_selects: mission_control || cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.dock_switcher_hover_selects),
            glass: cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.dock_switcher_glass),
            pointer_rest: rf_win::dock::panel::cursor(),
            pointer_free: false,
            plate: None,
            lens_placed: false,
            ring: (0, Instant::now()),
            opened: Instant::now(),
            mission_control,
            show_desktop_strip,
            filtered_monitor,
            desktops: if show_desktop_strip { rf_win::vdesktop::summaries(count) } else { Vec::new() },
            desktop_previews,
            renaming_desktop: None,
            _subs: vec![sub],
        }
    }

    fn refresh_desktop_strip(&mut self) {
        if self.show_desktop_strip {
            self.desktops = rf_win::vdesktop::summaries(self.session.items().len());
            let live: Vec<(isize, String)> = self.session.items().iter().map(|it| (it.hwnd, it.title.clone())).collect();
            self.desktop_previews = rf_win::vdesktop::desktop_preview_tiles(&live);
        }
    }

    fn begin_rename_desktop(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current_name) = self.desktops.get(index).map(|d| d.name.clone()) else { return };
        let input = cx.new(|cx| {
            let mut st = InputState::new(window, cx);
            st.set_value(&current_name, window, cx);
            st
        });
        let sub = cx.subscribe(&input, move |this, entity, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                let val = entity.read(cx).value().to_string();
                this.commit_rename_desktop(index, &val, cx);
            }
        });
        input.update(cx, |st, cx| st.focus(window, cx));
        self.renaming_desktop = Some((index, input, sub));
        cx.notify();
    }

    fn commit_rename_desktop(&mut self, index: usize, new_name: &str, cx: &mut Context<Self>) {
        self.renaming_desktop = None;
        if rf_win::vdesktop::rename_desktop(index, new_name) {
            self.refresh_desktop_strip();
        }
        cx.notify();
    }

    fn cancel_rename_desktop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming_desktop.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn reorder_desktop(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if self.closing || from == to {
            return;
        }
        if rf_win::vdesktop::reorder_desktop(from, to) {
            self.refresh_desktop_strip();
            cx.notify();
        }
    }

    fn move_window_to_new_desktop(&mut self, hwnd: isize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.moving_until = Some(Instant::now() + Duration::from_millis(800));
        let prefix = t!("Masaüstü").to_string();
        let task = cx.spawn(async move |this, cx| {
            let moved = cx
                .background_executor()
                .spawn(async move { rf_win::vdesktop::create_and_move_window(hwnd, &prefix).is_some() })
                .await;
            let _ = this.update(cx, |v, cx| {
                if moved {
                    v.reload_after_desktop_change(cx);
                }
            });
        });
        self._tasks.push(task);
    }

    /// Reloads the window list and desktop strip after switching, creating, closing a desktop,
    /// or moving a window to another desktop from Task View.
    fn reload_after_desktop_change(&mut self, cx: &mut Context<Self>) {
        // Clear any existing selection lens / live thumbnails before resizing the window so
        // an empty desktop never inherits a ghost lens from the previous desktop.
        self.thumbs = None;
        self.pictures.clear();
        self.plate = None;
        self.lens_placed = false;
        rf_win::glass::set_lens(self.hwnd, 0, None, false);

        let listing = rf_win::switcher::list(rf_win::switcher::ComRoute::OwnThread, rf_win::switcher::Options::default());
        let mut session = Session::open_from(listing.items, rf_win::switcher::chord::Scope::AllWindows, false, false);
        let plan = if self.mission_control {
            let top_bar_h = if self.show_desktop_strip { rf_win::switcher::layout::MISSION_TOP_BAR_H } else { 44.0 };
            let rects: Vec<[i32; 4]> = session.items().iter().map(|it| it.rect).collect();
            let p = rf_win::switcher::layout::plan_mission_control(&rects, self.work, self.layout.scale, top_bar_h);
            session.fit(&p);
            if self.show_desktop_strip {
                self.desktops = rf_win::vdesktop::summaries(session.items().len());
                let live: Vec<(isize, String)> = session.items().iter().map(|it| (it.hwnd, it.title.clone())).collect();
                self.desktop_previews = rf_win::vdesktop::desktop_preview_tiles(&live);
            }
            p
        } else {
            let mut p = rf_win::switcher::layout::plan(session.items().len(), self.work, self.layout.scale);
            session.fit(&p);
            if self.show_desktop_strip {
                self.desktops = rf_win::vdesktop::summaries(session.items().len());
                let live: Vec<(isize, String)> = session.items().iter().map(|it| (it.hwnd, it.title.clone())).collect();
                self.desktop_previews = rf_win::vdesktop::desktop_preview_tiles(&live);
                extend_window_for_strip(&mut p, self.work, self.desktops.len());
            }
            p
        };
        let rect = plan.window;
        self.session = session;
        self.layout = plan;
        self.load_icons(cx);
        let me = self.hwnd;
        cx.spawn(async move |this, cx| {
            geo::show_at(me, rect);
            rf_win::window::bring_to_front_quietly(me);
            let _ = this.update(cx, |v, cx| {
                if !v.closing {
                    v.show_pictures();
                    cx.notify();
                }
            });
        })
        .detach();
        cx.refresh_windows();
        cx.notify();
    }

    /// Reloads Task View when a global desktop shortcut (`Win+Ctrl+Left/Right/D/F4`) or Dock pill
    /// changes the active virtual desktop while Task View is open.
    pub fn reload_for_external_desktop_change(&mut self, cx: &mut Context<Self>) {
        if self.show_desktop_strip && !self.closing {
            self.reload_after_desktop_change(cx);
        }
    }

    fn switch_desktop(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        // Clicking the already-active desktop pill dismisses Task View cleanly (matches Windows 11).
        if self.desktops.iter().any(|d| d.index == index && d.active) {
            self.finish(Closing::Cancelled, cx);
            return;
        }
        self.moving_until = Some(Instant::now() + Duration::from_millis(800));
        let task = cx.spawn(async move |this, cx| {
            let switched = cx.background_executor().spawn(async move { rf_win::vdesktop::switch_to(index) }).await;
            let _ = this.update(cx, |v, cx| {
                if switched {
                    v.reload_after_desktop_change(cx);
                } else {
                    v.desktops = rf_win::vdesktop::summaries(v.session.items().len());
                    cx.notify();
                }
            });
        });
        self._tasks.push(task);
    }

    fn create_desktop(&mut self, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.moving_until = Some(Instant::now() + Duration::from_millis(800));
        let prefix = t!("Masaüstü").to_string();
        let task = cx.spawn(async move |this, cx| {
            let created = cx.background_executor().spawn(async move { rf_win::vdesktop::create_and_switch(&prefix).is_some() }).await;
            let _ = this.update(cx, |v, cx| {
                if created {
                    v.reload_after_desktop_change(cx);
                }
            });
        });
        self._tasks.push(task);
    }

    fn close_desktop_at(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.moving_until = Some(Instant::now() + Duration::from_millis(800));
        let task = cx.spawn(async move |this, cx| {
            let closed = cx.background_executor().spawn(async move { rf_win::vdesktop::close_desktop(index) }).await;
            let _ = this.update(cx, |v, cx| {
                if closed {
                    v.reload_after_desktop_change(cx);
                }
            });
        });
        self._tasks.push(task);
    }

    fn move_window_to_desktop(&mut self, hwnd: isize, target: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.moving_until = Some(Instant::now() + Duration::from_millis(600));
        let task = cx.spawn(async move |this, cx| {
            let moved = cx.background_executor().spawn(async move { rf_win::vdesktop::move_window(hwnd, target) }).await;
            let _ = this.update(cx, |v, cx| {
                if moved {
                    v.reload_after_desktop_change(cx);
                }
            });
        });
        self._tasks.push(task);
    }

    fn toggle_window_pin(&mut self, hwnd: isize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { rf_win::vdesktop::toggle_pin(hwnd); }).await;
            let _ = this.update(cx, |v, cx| {
                if v.show_desktop_strip {
                    v.desktops = rf_win::vdesktop::summaries(v.session.items().len());
                }
                cx.notify();
            });
        });
        self._tasks.push(task);
    }

    fn hold_open(&self, cx: &App) -> bool {
        self.renaming_desktop.is_some()
            || fluent_menu::is_open_for(self.wid, cx)
            || self.moving_until.is_some_and(|t| Instant::now() < t)
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }

    pub fn previous(&self) -> isize {
        self.previous
    }

    /// (cards, live pictures) for the log.
    pub fn counts(&self) -> (usize, usize) {
        (self.session.items().len(), self.pictures.iter().filter(|p| matches!(p, Some(Picture::Live(_)))).count())
    }

    /// The window is on the screen: the glass goes on (unless Settings › Dock › "Alt+Tab: glass background" is off, issue 1874),
    /// then the live pictures (after the glass, so that nothing of the engine can be above them), and the keyboard goes to the
    /// view. The icons are asked for.
    pub fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        // (the Dock panels' way: with the Dock's "Solid background" there is no glass, so no capture exclusion either; with glass on
        // Windows 10 every capture leaves the switcher out, and NVIDIA's desktop recording stopped at each Alt+Tab, issue 2249)
        if self.glass {
            if self.mission_control {
                let shape = [0.0, 0.0, self.layout.window.width() as f32, self.layout.window.height() as f32];
                self.popup = Some(PopupGlass::start_dock_panel_shaped(self.hwnd, self.dark, shape, 0.0));
            } else {
                self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, self.dark));
            }
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        self.show_pictures();
        if !self.hooked {
            window.focus(&self.focus, cx);
        }
        self.load_icons(cx);
        self.start_guard(cx);
        self.reveal_when_drawn(cx);
        cx.notify();
    }

    /// Puts the switcher, which stands there cloaked, on the screen once its glass has drawn, with the lens on the chosen card. WHY: it
    /// came up as an empty panel with its plain fill; the pictures of the windows and then the glass came one after the other, up to a
    /// tenth of a second later (the popups' glass is looked at every 50 ms).
    fn reveal_when_drawn(&mut self, cx: &mut Context<Self>) {
        let since = Instant::now();
        self._reveal = Some(cx.spawn(async move |this, cx| {
            while this.update(cx, |this, _| waits_for_glass(this.popup.as_mut().is_some_and(|g| g.starting()), since.elapsed())).unwrap_or(false) {
                cx.background_executor().timer(REVEAL_LOOK).await;
            }
            // (the card may have been chosen, or another one, before the glass knew the window; the glass needs a moment to draw it)
            let marked = this.update(cx, |this, _| rf_win::glass::set_lens(this.hwnd, 0, this.lens().filter(|_| !this.mission_control && this.on_glass()), false));
            if marked.is_ok() {
                cx.background_executor().timer(LENS_DRAWN).await;
            }
            let _ = this.update(cx, |this, cx| {
                this.opening = false;
                rf_win::window::set_cloaked(this.hwnd, false);
                rf_win::glass::set_opening(this.hwnd, false);
                log::info!("switcher: on the screen, complete, {:?} after it was asked for", this.opened.elapsed());
                cx.notify();
            });
        }));
    }

    /// The live pictures of the session's windows, at the layout's places (the registrations of an earlier set go with it).
    fn show_pictures(&mut self) {
        self.thumbs = None;
        let cards: Vec<(isize, bool, rf_win::dock::Rect)> =
            self.session.items().iter().enumerate().map(|(i, it)| (it.hwnd, it.no_live_picture(), self.layout.picture(i))).collect();
        // Shift DWM thumbnail destination rects by the window's client-area inset inside its outer
        // Win32 frame (`client_origin_in_window`): DWM positions thumbnails relative to the window's
        // outer rect while GPUI draws in client coordinates, so without this offset every live
        // preview sat shifted ~8 px left/up out of its card box.
        let origin = geo::client_origin_in_window(self.hwnd);
        let mut set = ThumbSet::new(Dwm, self.hwnd).with_origin(origin);
        self.pictures = set.show(&cards).into_iter().map(Some).collect();
        self.thumbs = Some(set);
    }

    /// While the window is open: a look at the foreground and the mouse every 50 ms. A click outside puts it away; a window that
    /// the foreground was refused (or that lost it) goes after the same grace the dock's panels have, which is what keeps a
    /// switcher that never got the keyboard from sitting over the monitor for ever. (The decision is `watch::should_dismiss`.)
    fn start_guard(&mut self, cx: &mut Context<Self>) {
        let mut grace_since = std::time::Instant::now();
        let hwnd = self.hwnd;
        self._guard = Some(cx.spawn(async move |this, cx| {
            let mut was_down = geo::any_button_down();
            let mut been_front = false;
            loop {
                cx.background_executor().timer(WATCH_EVERY).await;
                let Ok((hooked, held, rect)) = this.update(cx, |this, cx| (this.hooked, this.hold_open(cx), this.layout.window)) else {
                    break;
                };
                if held {
                    been_front = false;
                    grace_since = std::time::Instant::now();
                }
                let foreground = rf_win::dock::foreground_root();
                been_front |= !held && foreground == hwnd;
                let down = geo::any_button_down();
                let look = watch::Look {
                    hwnd,
                    foreground,
                    been_front,
                    since_open_ms: grace_since.elapsed().as_millis() as u64,
                    was_down,
                    down,
                    cursor: geo::cursor(),
                    rect,
                };
                was_down = down;
                if watch::should_dismiss_for(&look, hooked, held) {
                    let _ = this.update(cx, |this, cx| this.finish(Closing::LostForeground, cx));
                    break;
                }
            }
        }));
    }

    /// Asks for the icon of every distinct app that is not known yet, on worker threads (the shell answers them one at a time).
    fn load_icons(&mut self, cx: &mut Context<Self>) {
        let side = self.icon_px;
        let mut wanted: Vec<(String, bool, Vec<rf_win::dock::IconSource>)> = Vec::new();
        for item in self.session.items() {
            let key = item.icon_key(side);
            if self.icons.contains_key(&key) || wanted.iter().any(|(k, _, _)| *k == key) {
                continue;
            }
            // (a key that is a window's handle may mean another window at the next opening: those are not kept between openings)
            let stable = item.icon_key_is_stable();
            if let Some(img) = stable.then(|| cached_icon(&key)).flatten() {
                self.icons.insert(key, img);
                continue;
            }
            wanted.push((key, stable, item.icon_chain()));
        }
        for (key, stable, chain) in wanted {
            let task = cx.spawn(async move |this, cx| {
                let bgra = cx.background_executor().spawn(async move { icon_bgra_chain(&chain, side).ok() }).await;
                if let Some(img) = bgra.and_then(to_image) {
                    if stable {
                        remember_icon(key.clone(), img.clone());
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.icons.insert(key, img);
                        cx.notify();
                    });
                }
            });
            self._tasks.push(task);
        }
    }

    /// Takes everything the switcher made off the screen and out of the system: the pictures are unregistered, the glass is let go,
    /// the mark is taken off the window. After this the window may be removed.
    pub fn teardown(&mut self, _cx: &mut Context<Self>) {
        self.thumbs = None;
        self.popup = None;
        self._watch = None;
        self._guard = None;
        self._reveal = None;
        rf_win::glass::set_opening(self.hwnd, false);
        self._tasks.clear();
        rf_win::switcher::unmark_shell_window(self.hwnd);
    }

    // ---------------------------------------------------------------- what happens

    /// An effect of the chord (from this window's own keys, or from the host's keyboard hook).
    pub fn apply(&mut self, effect: Effect, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if fluent_menu::is_open_for(self.wid, cx) {
            match effect_while_menu_open(effect) {
                MenuChordAction::ReleaseToSticky => self.hooked = false,
                MenuChordAction::CloseMenu => {
                    self.hooked = false;
                    let wh = self.window_handle;
                    cx.defer(move |cx| {
                        let _ = wh.update(cx, |_, window, cx| fluent_menu::close(window, cx));
                    });
                }
                MenuChordAction::Ignore => {}
            }
            return;
        }
        match self.session.apply(effect) {
            Step::Nothing => {}
            Step::Redraw => {
                // a key moved the selection: the pointer has to go somewhere again before hovering takes it back
                self.pointer_rest = rf_win::dock::panel::cursor();
                self.pointer_free = false;
                cx.notify();
            }
            Step::Choose(hwnd) => self.finish(Closing::Chosen(hwnd), cx),
            Step::Cancel => self.finish(Closing::Cancelled, cx),
            Step::Close(hwnd, pid) => self.after_close(hwnd, pid, cx),
        }
    }

    /// The middle button on a card: that window is asked to close (issue 29: "CTRL + W closes the tab or middle click").
    fn close_card(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        if let Step::Close(hwnd, pid) = self.session.close_at(i) {
            self.after_close(hwnd, pid, cx);
        }
    }

    fn close_hwnd(&mut self, hwnd: isize, cx: &mut Context<Self>) {
        if let Some(i) = self.session.items().iter().position(|it| it.hwnd == hwnd) {
            self.close_card(i, cx);
        }
    }

    fn move_window_to_monitor(&mut self, hwnd: isize, number: u32, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(win) = rf_win::dock::winops::WinRef::of(hwnd) else { return };
        let me = self.hwnd;
        self.moving_until = Some(Instant::now() + Duration::from_millis(600));
        let task = cx.spawn(async move |this, cx| {
            let moved = cx.background_executor().spawn(async move { rf_win::dock::winmove::move_to_screen(win, number) }).await;
            let _ = this.update(cx, |this, cx| {
                this.moving_until = None;
                if this.closing {
                    return;
                }
                if !this.hooked {
                    rf_win::window::bring_to_front_quietly(me);
                } else {
                    rf_win::dock::panel::show_at(me, this.layout.window);
                }
                if moved {
                    this.show_pictures();
                    cx.notify();
                } else {
                    log::info!("switcher: could not move window {hwnd:#x} to display {number}");
                }
            });
        });
        self._tasks.push(task);
    }

    fn right_click(&mut self, i: usize, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        let Some(hwnd) = self.session.items().get(i).map(|it| it.hwnd) else { return };
        let screens = rf_win::dock::winmove::screens();
        let current = rf_win::dock::monitors::monitor_of_window(hwnd);
        let me = cx.entity().downgrade();
        let mut items: Vec<Item> = card_menu_plan(&screens, current)
            .into_iter()
            .map(|row| match row {
                CardMenuRow::MoveToMonitor { number, primary, current } => {
                    let me2 = me.clone();
                    let label = t!("{n}. ekrana taşı").replace("{n}", &number.to_string());
                    let item = Item::action(label, MenuIcon::Lucide(L::Monitor), move |_, cx| {
                        let _ = me2.update(cx, |this, cx| this.move_window_to_monitor(hwnd, number, cx));
                    })
                    .checked(current)
                    .enabled(!current);
                    if primary { item.hint(t!("Ana ekran")) } else { item }
                }
                CardMenuRow::Separator => Item::Separator,
                CardMenuRow::CloseWindow => {
                    let me2 = me.clone();
                    Item::action(t!("Pencereyi kapat"), MenuIcon::Lucide(L::X), move |_, cx| {
                        let _ = me2.update(cx, |this, cx| this.close_hwnd(hwnd, cx));
                    })
                }
            })
            .collect();
        if rf_win::vdesktop::is_enabled() {
            let desktops = rf_win::vdesktop::summaries(self.session.items().len());
            let pinned = rf_win::vdesktop::is_pinned(hwnd);
            let mut vdesk_rows: Vec<Item> = Vec::new();
            if desktops.len() >= 2 {
                let sub_rows: Vec<Item> = desktops
                    .into_iter()
                    .map(|d| {
                        let me2 = me.clone();
                        let idx = d.index;
                        Item::action(d.name, MenuIcon::Lucide(L::LayoutGrid), move |_, cx| {
                            let _ = me2.update(cx, |this, cx| this.move_window_to_desktop(hwnd, idx, cx));
                        })
                        .checked(d.active)
                        .enabled(!d.active)
                    })
                    .collect();
                vdesk_rows.push(Item::sub(t!("Masaüstüne taşı"), MenuIcon::Lucide(L::Layers), sub_rows));
            }
            let me_pin = me.clone();
            vdesk_rows.push(
                Item::action(t!("Tüm masaüstlerinde göster"), MenuIcon::Lucide(L::Pin), move |_, cx| {
                    let _ = me_pin.update(cx, |this, cx| this.toggle_window_pin(hwnd, cx));
                })
                .checked(pinned),
            );
            // Insert before CloseWindow (the last item) with a separator.
            let insert_at = items.len().saturating_sub(1);
            items.splice(insert_at..insert_at, vdesk_rows.into_iter().chain(std::iter::once(Item::Separator)));
        }
        // While Alt is held the switcher never takes the foreground (the keys come from the
        // hook); a focused menu would take it instead, and a full-screen program behind would
        // lose focus and leave full screen just to show the menu. Once Alt is released
        // (sticky), the menu may focus as usual.
        if self.hooked {
            fluent_menu::show_on_glass_passive(Menu { quick: Vec::new(), items }, pos, window, cx);
        } else {
            fluent_menu::show_on_glass(Menu { quick: Vec::new(), items }, pos, window, cx);
        }
        let me2 = me;
        fluent_menu::on_dismiss_for(
            self.wid,
            move |cx| {
                let _ = me2.update(cx, |this, cx| this.finish(Closing::LostForeground, cx));
            },
            cx,
        );
    }

    /// A card went out of the session: its window is asked to close the way its own close button asks (the program may still ask
    /// about unsaved work, behind the switcher), and the cards that are left are laid out anew in the same window, which takes the
    /// new layout's place and size. With no card left the switcher goes. `RUSTYFILES_SWITCHER_DRY_CLOSE` (any value) leaves the
    /// window alone: for a look at the new layout without closing anybody's window.
    fn after_close(&mut self, hwnd: isize, pid: u32, cx: &mut Context<Self>) {
        if std::env::var_os("RUSTYFILES_SWITCHER_DRY_CLOSE").is_none() {
            rf_win::dock::winops::close_window(rf_win::dock::winops::WinRef { hwnd, pid });
        }
        if self.session.is_empty() && !self.show_desktop_strip {
            return self.finish(Closing::Cancelled, cx);
        }
        if self.session.is_empty() {
            self.plate = None;
            self.lens_placed = false;
            rf_win::glass::set_lens(self.hwnd, 0, None, false);
        }
        let plan = if self.mission_control {
            let top_bar_h = if self.show_desktop_strip { rf_win::switcher::layout::MISSION_TOP_BAR_H } else { 44.0 };
            let rects: Vec<[i32; 4]> = self.session.items().iter().map(|it| it.rect).collect();
            let p = rf_win::switcher::layout::plan_mission_control(&rects, self.work, self.layout.scale, top_bar_h);
            self.session.fit(&p);
            if self.show_desktop_strip {
                self.refresh_desktop_strip();
            }
            p
        } else {
            let mut p = rf_win::switcher::layout::plan(self.session.items().len(), self.work, self.layout.scale);
            self.session.fit(&p);
            if self.show_desktop_strip {
                self.desktops = rf_win::vdesktop::summaries(self.session.items().len());
                extend_window_for_strip(&mut p, self.work, self.desktops.len());
            }
            p
        };
        let win_rect = plan.window;
        self.layout = plan;
        self.show_pictures();
        // (moving a window sends it messages: from a task, with nothing borrowed, as at the opening)
        let me = self.hwnd;
        cx.spawn(async move |_, _| {
            geo::show_at(me, win_rect);
        })
        .detach();
        cx.notify();
    }

    /// Whether the panel is drawn for a glass behind it.
    fn on_glass(&self) -> bool {
        self.opening || self.popup.as_ref().is_some_and(|g| !g.fallback())
    }

    /// The lens on the selected card.
    fn lens(&self) -> Option<rf_win::glass::LensSpec> {
        let i = self.session.selected()?;
        let (key, card) = (self.session.items().get(i)?.hwnd, self.layout.card(i));
        Some(rf_win::glass::LensSpec {
            key: key as u64,
            rect: [card.left as f32, card.top as f32, card.width() as f32, card.height() as f32],
            clip: [0.0, 0.0, self.layout.window.width() as f32, self.layout.window.height() as f32],
            radius: CARD_RADIUS * self.layout.scale,
        })
    }

    /// Puts the mark on the selected card. With glass behind the panel it is a lens, a clear piece of glass that the engine slides from
    /// card to card with its own springs and at the display's own rate; the live pictures are above it. Without glass it is a plate the
    /// view paints, moving the same way. Returns the plate's place (device px) and how far the ring on the card has faded in.
    fn mark(&mut self, window: &mut Window) -> (Option<[f32; 4]>, f32) {
        let Some((key, card)) = self.session.selected().and_then(|i| self.session.items().get(i).map(|it| (it.hwnd, self.layout.card(i)))) else {
            self.plate = None;
            rf_win::glass::set_lens(self.hwnd, 0, None, false);
            return (None, 0.0);
        };
        let animate = crate::settings::animations();
        if self.mission_control {
            self.plate = None;
            self.lens_placed = false;
            rf_win::glass::set_lens(self.hwnd, 0, None, false);
            return (None, 1.0);
        }
        if self.on_glass() {
            self.plate = None;
            rf_win::glass::set_lens(self.hwnd, 0, self.lens(), animate && self.lens_placed);
            // (the first card is marked at once: a quick Alt+Tab is over before a lens could have faded in)
            let first = !std::mem::replace(&mut self.lens_placed, true);
            if self.ring.0 != key {
                let since = if first || !animate { None } else { Some(Instant::now()) };
                self.ring = (key, since.unwrap_or_else(|| Instant::now().checked_sub(RING_IN).unwrap_or_else(Instant::now)));
            }
            let t = (self.ring.1.elapsed().as_secs_f32() / RING_IN.as_secs_f32()).min(1.0);
            if t < 1.0 {
                window.request_animation_frame();
            }
            return (None, t * t * (3.0 - 2.0 * t));
        }
        self.lens_placed = false;
        let now = self.opened.elapsed().as_secs_f32() * 1000.0;
        let plate = self.plate.get_or_insert_with(|| Plate::at(key, card));
        plate.go(key, card, now, animate);
        let (place, moving) = plate.place(now);
        if moving {
            window.request_animation_frame();
        }
        (Some(place), 0.0)
    }

    fn finish(&mut self, how: Closing, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.chord.closed_elsewhere();
        cx.defer(move |cx| super::close(how, cx));
    }

    fn key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &ev.keystroke.modifiers;
        let k = ev.keystroke.key.as_str();
        if self.renaming_desktop.is_some() {
            if k == "escape" {
                self.cancel_rename_desktop(window, cx);
                cx.stop_propagation();
            }
            return;
        }
        // Inside Win+Tab Mission Control, allow renaming (`F2`), switching, creating, and closing virtual desktops:
        if self.show_desktop_strip && !self.closing {
            if !m.control && !m.alt && !m.shift && k == "f2" {
                if let Some(active) = self.desktops.iter().find(|d| d.active).map(|d| d.index) {
                    self.begin_rename_desktop(active, window, cx);
                }
                cx.stop_propagation();
                return;
            }
            if m.control && !m.alt && !m.shift {
                match k {
                    "left" => {
                        let prev = self.desktops.iter().find(|d| d.active).and_then(|d| d.index.checked_sub(1));
                        if let Some(i) = prev {
                            self.switch_desktop(i, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    "right" => {
                        let next = self.desktops.iter().find(|d| d.active).map(|d| d.index + 1).filter(|&i| i < self.desktops.len());
                        if let Some(i) = next {
                            self.switch_desktop(i, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    "d" | "n" => {
                        self.create_desktop(cx);
                        cx.stop_propagation();
                        return;
                    }
                    "f4" => {
                        if let Some(active) = self.desktops.iter().find(|d| d.active).map(|d| d.index) {
                            if self.desktops.len() > 1 {
                                self.close_desktop_at(active, cx);
                            }
                        }
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
            if !m.control && !m.alt && !m.shift {
                match k {
                    "pageup" | "[" => {
                        let prev = self.desktops.iter().find(|d| d.active).and_then(|d| d.index.checked_sub(1));
                        if let Some(i) = prev {
                            self.switch_desktop(i, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    "pagedown" | "]" => {
                        let next = self.desktops.iter().find(|d| d.active).map(|d| d.index + 1).filter(|&i| i < self.desktops.len());
                        if let Some(i) = next {
                            self.switch_desktop(i, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    d if d.len() == 1 && matches!(d.as_bytes()[0], b'1'..=b'9') => {
                        let target = (d.as_bytes()[0] - b'1') as usize;
                        if target < self.desktops.len() && !self.desktops[target].active {
                            self.switch_desktop(target, cx);
                        }
                        cx.stop_propagation();
                        return;
                    }
                    _ => {}
                }
            }
        }
        let reaction = self.chord.feed(keys::key_down(k, m.shift, m.alt));
        if let Some(effect) = reaction.effect {
            self.apply(effect, cx);
        }
        if reaction.swallow {
            cx.stop_propagation();
        }
    }

    /// The pointer moved over card `i`: with `hover_selects` it becomes the selection once the pointer has left where it rested.
    fn hover(&mut self, i: usize, cx: &mut Context<Self>) {
        if !self.hover_selects || self.closing {
            return;
        }
        if !self.pointer_free {
            let slack = (POINTER_SLACK * self.layout.scale).round() as i32;
            if pointer_rests(self.pointer_rest, rf_win::dock::panel::cursor(), slack) {
                return;
            }
            self.pointer_free = true;
        }
        if self.session.hover(i) == Step::Redraw {
            cx.notify();
        }
    }

    fn click(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.closing || fluent_menu::is_open_for(self.wid, cx) {
            return;
        }
        if let Step::Choose(hwnd) = self.session.click(i) {
            self.finish(Closing::Chosen(hwnd), cx);
        }
    }
}

/// How round a card, and the mark on the selected one, is (logical px).
const CARD_RADIUS: f32 = 12.0;
/// How long the ring on a card takes to fade in: the lens is on the card by then.
const RING_IN: Duration = Duration::from_millis(220);

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

impl Render for SwitcherView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let mc = self.mission_control;
        let glass_running = self.on_glass();
        let fill = if mc {
            if self.glass && glass_running {
                if self.dark { with_alpha(rgb(0x090D16).into(), 0.42) } else { with_alpha(rgb(0x101828).into(), 0.34) }
            } else {
                if self.dark { with_alpha(rgb(0x0D1322).into(), 0.88) } else { with_alpha(rgb(0x1A2438).into(), 0.82) }
            }
        } else if self.glass {
            glass_watch::panel_fill(self.dark, !glass_running)
        } else {
            with_alpha(glass_watch::panel_fill(self.dark, true), 1.0)
        };
        let scale = self.layout.scale;
        let lg = move |v: i32| px(v as f32 / scale);
        let wash = if mc {
            with_alpha(rgb(0xFFFFFF).into(), 0.08)
        } else if self.dark {
            with_alpha(rgb(0xFFFFFF).into(), 0.07)
        } else {
            with_alpha(rgb(0x000000).into(), 0.06)
        };
        let letterbox = if mc {
            with_alpha(rgb(0x000000).into(), 0.24)
        } else if self.dark {
            with_alpha(rgb(0x000000).into(), 0.28)
        } else {
            with_alpha(rgb(0x000000).into(), 0.10)
        };
        let selected = self.session.selected();
        let font = if mc { 12.5 } else { (12.0 * self.layout.factor).max(10.0) };
        let fg_text = if mc { gpui::white() } else { theme.text };
        let fg_muted = if mc { with_alpha(gpui::white(), 0.72) } else { theme.text_secondary };

        let mut root = div()
            .id("switcher")
            .relative()
            .size_full()
            .bg(fill)
            .text_color(fg_text)
            .text_size(px(13.))
            .track_focus(&self.focus)
            .key_context("Switcher")
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.key_down(ev, window, cx)))
            .when(mc, |d| {
                // Clicking anywhere on the empty Mission Control backdrop dismisses cleanly (macOS behavior).
                d.on_click(cx.listener(|this, _, _, cx| {
                    if this.renaming_desktop.is_none() {
                        this.finish(Closing::Cancelled, cx);
                    }
                }))
            });

        let top_bar_h = rf_win::switcher::layout::MISSION_TOP_BAR_H;
        let desktop_strip: Option<AnyElement> = self.show_desktop_strip.then(|| {
            let can_close = self.desktops.len() > 1;
            let border = if mc || self.dark { with_alpha(rgb(0xFFFFFF).into(), 0.16) } else { with_alpha(rgb(0x000000).into(), 0.12) };
            let preview_bg = if mc {
                with_alpha(rgb(0x1E293B).into(), 0.72)
            } else if self.dark {
                with_alpha(rgb(0x0F172A).into(), 0.58)
            } else {
                with_alpha(rgb(0xCBD5E1).into(), 0.55)
            };
            let tile_fill = if mc || self.dark { with_alpha(rgb(0xF1F5F9).into(), 0.28) } else { with_alpha(rgb(0x1E293B).into(), 0.16) };
            let tile_top_fill = with_alpha(theme.accent, if mc || self.dark { 0.52 } else { 0.28 });
            let renaming_idx = self.renaming_desktop.as_ref().map(|(i, _, _)| *i);
            let renaming_input = self.renaming_desktop.as_ref().map(|(_, inp, _)| inp.clone());
            let strip_h = if mc { top_bar_h } else { DESKTOP_STRIP_H };
            let strip_bg = if mc { with_alpha(rgb(0x0B101D).into(), 0.44) } else { transparent_black() };

            let cards = div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(if mc { 16. } else { 10. }))
                .children(self.desktops.iter().map(|d| {
                    let idx = d.index;
                    let active = d.active;
                    let name: SharedString = d.name.clone().into();
                    let win_count = d.window_count;
                    let is_renaming = renaming_idx == Some(idx);
                    let tiles = self.desktop_previews.get(idx).cloned().unwrap_or_default();
                    let tile_len = tiles.len();
                    let card_w = if mc { 168.0_f32 } else { 152.0_f32 };
                    let preview_w = if mc { 156.0_f32 } else { 140.0_f32 };
                    let preview_h = if mc { 84.0_f32 } else { 54.0_f32 };
                    let preview_canvas = div()
                        .relative()
                        .w(px(preview_w))
                        .h(px(preview_h))
                        .rounded(px(if mc { 8. } else { 6. }))
                        .overflow_hidden()
                        .bg(preview_bg)
                        .border_2()
                        .border_color(if active {
                            if mc { with_alpha(gpui::white(), 0.92) } else { with_alpha(theme.accent, 0.75) }
                        } else {
                            border
                        })
                        .children(tiles.into_iter().enumerate().map(|(ti, t_item)| {
                            let [rx, ry, rw, rh] = t_item.norm_rect;
                            let is_front = ti + 1 == tile_len;
                            div()
                                .absolute()
                                .left(px((rx * preview_w).max(3.0)))
                                .top(px((ry * preview_h).max(3.0)))
                                .w(px((rw * preview_w).max(18.0).min(preview_w - 6.0)))
                                .h(px((rh * preview_h).max(12.0).min(preview_h - 6.0)))
                                .rounded(px(3.))
                                .bg(if is_front { tile_top_fill } else { tile_fill })
                                .border_1()
                                .border_color(if is_front { with_alpha(gpui::white(), 0.65) } else { border })
                        }))
                        .when(win_count == 0, |el| {
                            el.flex().items_center().justify_center().child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(fg_muted)
                                    .opacity(0.65)
                                    .child(t!("Boş")),
                            )
                        })
                        .child(
                            div()
                                .absolute()
                                .top(px(4.))
                                .left(px(5.))
                                .px_1()
                                .rounded(px(4.))
                                .bg(if active { theme.accent } else { with_alpha(rgb(0x000000).into(), 0.50) })
                                .text_size(px(9.5))
                                .font_weight(FontWeight::BOLD)
                                .text_color(gpui::white())
                                .child(format!("{}", idx + 1)),
                        )
                        .when(win_count > 0, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .bottom(px(4.))
                                    .right(px(5.))
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(with_alpha(rgb(0x000000).into(), 0.50))
                                    .text_size(px(9.5))
                                    .text_color(gpui::white())
                                    .child(format!("{win_count}")),
                            )
                        });

                    let footer = if is_renaming && let Some(inp) = renaming_input.clone() {
                        div()
                            .w(px(preview_w))
                            .h(px(22.))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(crate::text_menu::input(&inp).filled(px(22.), wash))
                            .into_any_element()
                    } else {
                        div()
                            .w(px(preview_w))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_center()
                                    .text_size(px(12.))
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .id(("vdesk-rename", idx))
                                    .size(px(17.))
                                    .rounded(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(fg_muted)
                                    .opacity(0.65)
                                    .hover(|s| s.opacity(1.0).bg(wash).text_color(fg_text))
                                    .child(rf_ui::Icon::new(L::Pencil).size(px(10.)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.begin_rename_desktop(idx, window, cx);
                                    })),
                            )
                            .when(can_close, |el| {
                                el.child(
                                    div()
                                        .id(("vdesk-close", idx))
                                        .size(px(17.))
                                        .rounded(px(4.))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_color(fg_muted)
                                        .hover(|s| s.bg(theme.danger).text_color(gpui::white()))
                                        .child(rf_ui::Icon::new(L::X).size(px(10.5)))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_desktop_at(idx, cx);
                                        })),
                                )
                            })
                            .into_any_element()
                    };

                    div()
                        .id(("vdesk-pill", idx))
                        .w(px(card_w))
                        .p_1p5()
                        .rounded(px(10.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .when(!mc, |el| {
                            el.border_1()
                                .when(active, |el| {
                                    el.bg(with_alpha(theme.accent, 0.20))
                                        .border_color(theme.accent)
                                        .text_color(fg_text)
                                        .font_weight(FontWeight::SEMIBOLD)
                                })
                                .when(!active, |el| {
                                    el.bg(wash)
                                        .border_color(border)
                                        .text_color(fg_muted)
                                        .hover(|s| s.text_color(fg_text).border_color(theme.accent))
                                })
                        })
                        .when(mc, |el| {
                            el.text_color(if active { fg_text } else { fg_muted })
                                .when(active, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .hover(|s| s.bg(with_alpha(gpui::white(), 0.08)).text_color(fg_text))
                        })
                        .on_drag(DragDesktop { index: idx, name: name.clone(), dark: self.dark }, |d, _, _, cx| {
                            cx.new(|_| DragDesktopBadge { name: d.name.clone(), dark: d.dark })
                        })
                        .drag_over::<DragCard>(move |s, _, _, _| s.bg(with_alpha(theme.accent, 0.35)))
                        .drag_over::<DragDesktop>(move |s, _, _, _| s.bg(with_alpha(theme.accent, 0.28)))
                        .on_drop(cx.listener(move |this, card: &DragCard, _, cx| {
                            this.move_window_to_desktop(card.hwnd, idx, cx);
                        }))
                        .on_drop(cx.listener(move |this, drag: &DragDesktop, _, cx| {
                            this.reorder_desktop(drag.index, idx, cx);
                        }))
                        .child(preview_canvas)
                        .child(footer)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.renaming_desktop.is_some() {
                                return;
                            }
                            cx.stop_propagation();
                            this.switch_desktop(idx, cx);
                        }))
                }));

            // macOS-style right-edge `+` Add Space button in Mission Control (or inline card in compact mode).
            let add_btn = div()
                .id("vdesk-add")
                .when(mc, |d| {
                    d.absolute()
                        .right(px(28.))
                        .top(px(30.))
                        .size(px(44.))
                        .rounded_full()
                        .bg(with_alpha(gpui::white(), 0.14))
                        .border_1()
                        .border_color(with_alpha(gpui::white(), 0.22))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(gpui::white())
                        .hover(|s| s.bg(with_alpha(gpui::white(), 0.24)).border_color(with_alpha(gpui::white(), 0.45)))
                        .child(rf_ui::Icon::new(L::Plus).size(px(20.)))
                })
                .when(!mc, |d| {
                    d.w(px(116.))
                        .h(px(90.))
                        .p_2()
                        .rounded(px(10.))
                        .border_1()
                        .border_color(border)
                        .bg(wash)
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_1p5()
                        .text_xs()
                        .text_color(fg_muted)
                        .hover(|s| s.text_color(fg_text).border_color(theme.accent))
                        .child(rf_ui::Icon::new(L::Plus).size(px(18.)))
                        .child(div().text_center().text_size(px(11.)).child(t!("Yeni masaüstü")))
                })
                .cursor_pointer()
                .drag_over::<DragCard>(move |s, _, _, _| s.bg(with_alpha(theme.accent, 0.45)).border_color(gpui::white()))
                .on_drop(cx.listener(|this, card: &DragCard, _, cx| {
                    this.move_window_to_new_desktop(card.hwnd, cx);
                }))
                .on_click(cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.create_desktop(cx);
                }));

            div()
                .id("switcher-vdesk-strip")
                .absolute()
                .left_0()
                .right_0()
                .when(mc, |d| d.top_0().border_b_1())
                .when(!mc, |d| d.bottom_0().border_t_1())
                .h(px(strip_h))
                .px_6()
                .py_2()
                .bg(strip_bg)
                .border_color(border)
                .flex()
                .items_center()
                .justify_center()
                .gap_3()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(cards)
                .child(add_btn)
                .into_any_element()
        });

        if self.session.is_empty() {
            // Clear any HyperGlass lens or plate left over from the previous desktop before returning.
            self.plate = None;
            self.lens_placed = false;
            rf_win::glass::set_lens(self.hwnd, 0, None, false);
            let empty_msg = if self.filtered_monitor { t!("Bu ekranda açık pencere yok") } else { t!("Açık pencere yok") };
            return root
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .when(self.show_desktop_strip && mc, |d| d.top(px(top_bar_h)))
                        .when(self.show_desktop_strip && !mc, |d| d.bottom(px(DESKTOP_STRIP_H)))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap_1()
                        .child(div().text_color(fg_muted).child(empty_msg))
                        .when(self.filtered_monitor, |d| {
                            d.child(div().text_xs().text_color(fg_muted).opacity(0.75).child(t!("Win+Alt+Tab tüm ekranları gösterir")))
                        }),
                )
                .children(desktop_strip)
                .into_any_element();
        }

        let (plate, ring) = self.mark(window);
        if let Some([l, t, r, b]) = plate {
            // (under the cards, so that the titles and the pictures stay above it)
            root = root.child(
                div()
                    .absolute()
                    .left(px(l / scale))
                    .top(px(t / scale))
                    .w(px((r - l) / scale))
                    .h(px((b - t) / scale))
                    .rounded(px(CARD_RADIUS))
                    .bg(with_alpha(theme.accent, 0.22))
                    .border_2()
                    .border_color(theme.accent),
            );
        }
        for (i, item) in self.session.items().iter().enumerate() {
            let card = self.layout.card(i);
            let pic = self.layout.picture(i);
            let label = self.layout.label(i);
            let is_selected = selected == Some(i);
            let icon = self.icons.get(&item.icon_key(self.icon_px)).cloned();
            let live_rect = match self.pictures.get(i) {
                Some(Some(Picture::Live(r))) => Some(*r),
                _ => None,
            };
            let live = live_rect.is_some();
            // In Mission Control, shrink each card frame tightly around its actual DWM live
            // thumbnail rectangle (keeping the header bar right above the preview) so every card
            // hugs its real window aspect ratio with zero empty side/bottom gaps.
            let (card_rect, pic_rect, label_rect) = if mc
                && let Some(lr) = live_rect
            {
                let inset_px = (pic.left - card.left).max(6);
                let header_h = (pic.top - card.top).max(inset_px);
                let tight_card = rf_win::dock::Rect::new(
                    lr.left - inset_px,
                    lr.top - header_h,
                    lr.right + inset_px,
                    lr.bottom + inset_px,
                );
                let tight_label = rf_win::dock::Rect::new(
                    tight_card.left + inset_px,
                    tight_card.top + inset_px,
                    tight_card.right - inset_px,
                    tight_card.top + inset_px + label.height(),
                );
                (tight_card, lr, tight_label)
            } else {
                (card, pic, label)
            };
            let icon_side = self.layout.small_icon();
            let big = self.layout.large_icon();
            let title: SharedString = item.shown_title().map_or_else(|| t!("(adsız)").into(), SharedString::from);
            let close_label = format!("{}: {}", t!("Pencereyi kapat"), title);
            let card_label = title.clone();
            let picture_box = div()
                .absolute()
                .left(lg(pic_rect.left - card_rect.left))
                .top(lg(pic_rect.top - card_rect.top))
                .w(lg(pic_rect.width()))
                .h(lg(pic_rect.height()))
                .rounded(px(6.))
                .bg(letterbox)
                .flex()
                .items_center()
                .justify_center()
                // (a live picture is drawn over this box by DWM; the large icon is for the windows that have none)
                .when(!live, |d| d.when_some(icon.clone(), |d, img| d.child(gpui::img(img).size(lg(big)))));
            let is_pinned_all = self.show_desktop_strip && rf_win::vdesktop::is_pinned(item.hwnd);
            let row = div()
                .absolute()
                .left(lg(label_rect.left - card_rect.left))
                .top(lg(label_rect.top - card_rect.top))
                .w(lg(label_rect.width()))
                .h(lg(label_rect.height()))
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().size(lg(icon_side)).flex_shrink_0().when_some(icon, |d, img| d.child(gpui::img(img).size(lg(icon_side)))))
                .child(div().flex_1().min_w_0().truncate().text_size(px(font)).child(title.clone()))
                .when(is_pinned_all, |d| {
                    d.child(
                        div()
                            .size(lg((icon_side * 8 / 10).max(12)))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(theme.accent)
                            .child(rf_ui::Icon::new(L::Pin).size(lg((icon_side * 6 / 10).max(10)))),
                    )
                })
                // The close button, in the card's upper right corner, on the selected card and on the card under the pointer.
                // Its room is kept on every card, so that a title does not move when the selection does.
                .child(
                    rf_ui::a11y::button(div().id(("switcher-x", i)), close_label)
                        .size(lg(icon_side))
                        .flex_shrink_0()
                        .rounded(px(4.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(if is_selected { 1.0 } else { 0.0 })
                        .group_hover("switcher-card", |s| s.opacity(1.0))
                        .text_color(theme.text_secondary)
                        .hover(|s| s.bg(theme.danger).text_color(gpui::white()))
                        .child(rf_ui::Icon::new(L::X).size(lg((icon_side * 7 / 10).max(8))))
                        // (the card's own click chooses the window: the press and the click end here)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.close_card(i, cx);
                        })),
                );
            let card_bg = if is_selected {
                if mc { with_alpha(gpui::white(), 0.14) } else { transparent_black() }
            } else if mc {
                with_alpha(rgb(0x0F172A).into(), 0.42)
            } else {
                wash
            };
            let card_border = if mc {
                if is_selected { with_alpha(gpui::white(), 0.85) } else { with_alpha(gpui::white(), 0.14) }
            } else {
                transparent_black()
            };
            root = root.child(
                rf_ui::a11y::option(div().id(("switcher-card", i)), card_label, is_selected)
                    .absolute()
                    .left(lg(card_rect.left))
                    .top(lg(card_rect.top))
                    .w(lg(card_rect.width()))
                    .h(lg(card_rect.height()))
                    .rounded(px(CARD_RADIUS))
                    .bg(card_bg)
                    .when(mc, |d| d.border_1().border_color(card_border))
                    .group("switcher-card")
                    // by default the pointer only lights a card up; the selection is the keys' (Discord, 2026-12-06: "while switching it
                    // keeps interrupted by the mouse, while default explorer don't do that"), a click chooses. With `hover_selects` the
                    // card under the pointer becomes the selection (Discord, 2026-12-07: pointing at a card and letting go of Alt).
                    .when(!is_selected, |d| {
                        d.hover(move |s| {
                            if mc {
                                s.bg(with_alpha(gpui::white(), 0.16)).border_color(with_alpha(gpui::white(), 0.55))
                            } else {
                                s.bg(with_alpha(theme.accent, 0.10))
                            }
                        })
                    })
                    .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| this.hover(i, cx)))
                    .cursor_pointer()
                    .when(self.show_desktop_strip, |d| {
                        let payload = DragCard { hwnd: item.hwnd, title: title.clone(), dark: self.dark };
                        d.on_drag(payload, |p, _, _, cx| cx.new(|_| DragCardBadge { title: p.title.clone(), dark: p.dark }))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.click(i, cx);
                    }))
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.close_card(i, cx);
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.right_click(i, ev.position, window, cx);
                    }))
                    .child(picture_box)
                    .child(row)
                    // (the ring is a layer of its own: a border on the card would move its children, and the live pictures sit at
                    // the layout's positions)
                    .when(is_selected && ring > 0.0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .rounded(px(CARD_RADIUS))
                                .border_2()
                                .border_color(if mc { with_alpha(gpui::white(), 0.9 * ring) } else { with_alpha(theme.accent, 0.8 * ring) }),
                        )
                    }),
            );
        }
        root.children(desktop_strip).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use rf_win::dock::Rect;
    use rf_win::dock::winmove::Screen;
    use rf_win::switcher::chord::{Dir, Effect, Scope};

    use super::{CardMenuRow, MenuChordAction, card_menu_plan, effect_while_menu_open, should_dismiss_on_deactivation};

    #[test]
    fn card_menu_lists_monitors_only_with_two_or_more_and_marks_current() {
        let s = |number, handle, primary| Screen {
            number,
            handle,
            rect: Rect::new(0, 0, 1920, 1080),
            work: Rect::new(0, 0, 1920, 1032),
            primary,
        };
        assert_eq!(card_menu_plan(&[s(1, 10, true)], Some(10)), vec![CardMenuRow::CloseWindow]);
        assert_eq!(
            card_menu_plan(&[s(1, 10, true), s(2, 20, false)], Some(20)),
            vec![
                CardMenuRow::MoveToMonitor { number: 1, primary: true, current: false },
                CardMenuRow::MoveToMonitor { number: 2, primary: false, current: true },
                CardMenuRow::Separator,
                CardMenuRow::CloseWindow,
            ]
        );
    }

    #[test]
    fn releasing_alt_while_menu_is_open_transitions_to_sticky_without_choosing() {
        assert_eq!(effect_while_menu_open(Effect::Choose), MenuChordAction::ReleaseToSticky);
        assert_eq!(effect_while_menu_open(Effect::Cancel), MenuChordAction::CloseMenu);
        assert_eq!(effect_while_menu_open(Effect::Step { backwards: false }), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Move(Dir::Right)), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Close), MenuChordAction::Ignore);
        assert_eq!(effect_while_menu_open(Effect::Open { scope: Scope::AllWindows, backwards: false }), MenuChordAction::Ignore);
    }

    #[test]
    fn the_switcher_waits_for_its_glass_but_not_for_ever() {
        assert!(super::waits_for_glass(true, std::time::Duration::from_millis(30)));
        assert!(!super::waits_for_glass(false, std::time::Duration::from_millis(30)), "drawn, given up, or no glass at all");
        assert!(!super::waits_for_glass(true, super::REVEAL_WAIT), "it comes up with its plain fill");
    }

    #[test]
    fn deactivation_does_not_dismiss_a_hooked_switcher() {
        assert!(!should_dismiss_on_deactivation(true, true, false));
        assert!(!should_dismiss_on_deactivation(true, false, false));
        assert!(should_dismiss_on_deactivation(false, true, false));
        assert!(!should_dismiss_on_deactivation(false, false, false));
        assert!(!should_dismiss_on_deactivation(false, true, true));
    }
}

/// How far (px at 100 % scale, along either axis) the pointer may drift from where it rested and still count as resting: more than
/// a hand lying on the mouse moves it, far less than the way to another card.
const POINTER_SLACK: f32 = 12.0;

/// Whether the pointer still rests where it did (`None` for either: it cannot be told, so it counts as moved).
fn pointer_rests(rest: Option<(i32, i32)>, now: Option<(i32, i32)>, slack: i32) -> bool {
    matches!((rest, now), (Some(a), Some(b)) if (a.0 - b.0).abs() <= slack && (a.1 - b.1).abs() <= slack)
}

#[cfg(test)]
mod pointer_tests {
    use super::pointer_rests;

    #[test]
    fn a_card_under_a_pointer_that_never_moved_is_not_chosen_by_hovering() {
        assert!(pointer_rests(Some((800, 500)), Some((800, 500)), 12), "the window appeared under a still pointer");
        assert!(!pointer_rests(None, Some((800, 500)), 12), "unknown at the start: hovering works as before");
        assert!(!pointer_rests(Some((800, 500)), None, 12));
    }

    /// A hand lying on the mouse moves the pointer a little: that is not a choice. Going on towards a card is.
    #[test]
    fn a_pointer_that_only_trembles_is_resting_and_one_that_goes_somewhere_is_not() {
        assert!(pointer_rests(Some((800, 500)), Some((803, 498)), 12), "a pixel or two");
        assert!(pointer_rests(Some((800, 500)), Some((788, 512)), 12), "up to the slack, either way");
        assert!(!pointer_rests(Some((800, 500)), Some((813, 500)), 12), "past the slack, across");
        assert!(!pointer_rests(Some((800, 500)), Some((800, 487)), 12), "past the slack, up");
        assert!(!pointer_rests(Some((800, 500)), Some((801, 500)), 0), "with no slack any move counts");
    }
}
