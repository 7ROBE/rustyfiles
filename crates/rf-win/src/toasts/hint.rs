//! The bell's dot while the panel is closed: the number of notifications, kept fresh by ONE cheap signal.
//!
//! THE SIGNAL is a plain directory-change wait (`ReadDirectoryChangesW`, through `crate::watch`) on Windows' notification folder,
//! `%LOCALAPPDATA%\Microsoft\Windows\Notifications`, where the notification database lives. A change there is only a HINT that the
//! list may have changed: the worker then waits for the folder to settle ([`super::HINT_SETTLE`]), keeps at least
//! [`super::HINT_MIN_GAP`] between two reads (the rule is [`super::read_at`], kept by [`HintTimer`]), and counts the list once. Nothing polls: with no change in the folder the thread
//! sleeps in a channel and the only other wake-up is the panel closing. While the bell's panel is open the worker is paused ([`Dot::pause`]): the
//! panel watches the folder itself, and a second read of the same list for a hint would only be waste. That every new notification touches the folder is an
//! observation of the research and is not guaranteed by Windows; if the folder cannot be watched ([`Dot::hinted`] is false) the dot is only as
//! fresh as the last time the panel was open, and the panel says what it saw when it closes ([`Dot::set`]).
//!
//! Only a COUNT is kept: the notifications read for it are dropped on the spot, with their texts.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use super::{Access, HintNotice, HintTimer, Toast};
use crate::sysstatus::{Subscription, init_mta};
use crate::watch::DirWatch;

/// What the dot knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotCount {
    pub access: Access,
    pub count: usize,
}

/// One notification-folder update: the badge count plus any genuinely new toasts that arrived
/// since the previous reading (empty when arrival watching is disabled or on the initial boot read).
#[derive(Clone, Debug)]
pub struct DotEvent {
    pub count: DotCount,
    pub arrived: Vec<Toast>,
}

enum Msg {
    /// The folder changed at this instant.
    Hint(Instant),
    /// The panel reported a reading: take it as the count (no read) and remember its seen toast IDs.
    Set(DotCount, Option<Vec<u32>>),
    /// The panel opened (true) or went away (false).
    Pause(bool),
    Quit,
}

/// The folder Windows keeps the notification database in.
pub fn notifications_dir() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join(r"Microsoft\Windows\Notifications"))
}

/// Modified time and byte length of Windows' notification database files. Cheap (`stat` only, never opens the files), used before
/// and after a read to detect when `GetNotificationsAsync` itself made Windows write to the watched folder (issue 824).
pub(super) fn db_stamp(dir: &Path) -> [(Option<SystemTime>, u64); 3] {
    let one = |name: &str| {
        std::fs::metadata(dir.join(name))
            .ok()
            .map(|m| (m.modified().ok(), m.len()))
            .unwrap_or((None, 0))
    };
    [one("wpndatabase.db"), one("wpndatabase.db-wal"), one("wpndatabase.db-shm")]
}

pub(super) fn log_notice(where_from: &str, notice: HintNotice) {
    match notice {
        HintNotice::None => {}
        HintNotice::SelfWriteEchoIgnored => {
            log::info!("notifications ({where_from}): reading the list modified the notification database; ignoring self-triggered folder echoes (issue 824)");
        }
        HintNotice::SlowedDown => {
            log::info!("notifications ({where_from}): the folder keeps changing but the count does not; slowing hint reads down (issue 824)");
        }
        HintNotice::Stopped => {
            log::warn!("notifications ({where_from}): the folder keeps changing after self-writing reads; stopping hint reads until the panel opens (issue 824)");
        }
    }
}

/// The dot's worker. Dropping it ends the thread and the folder watch.
pub struct Dot {
    tx: Sender<Msg>,
    hinted: bool,
    _watch: Option<DirWatch>,
    _end: Subscription,
}

impl Dot {
    /// Whether the folder is being watched (else the count only changes when [`set`](Dot::set) says so).
    pub fn hinted(&self) -> bool {
        self.hinted
    }

    /// The panel opened (hint reads stop: it reads the list itself) or went away (reads only if the panel closed before reporting).
    pub fn pause(&self, paused: bool) {
        let _ = self.tx.send(Msg::Pause(paused));
    }

    /// The panel reported what it saw.
    pub fn set(&self, c: DotCount) {
        let _ = self.tx.send(Msg::Set(c, None));
    }

    /// The panel reported what it saw along with the toast IDs currently visible there, so closing
    /// the panel never re-pops already-viewed notifications as fresh banners.
    pub fn set_with_seen(&self, c: DotCount, seen_ids: Vec<u32>) {
        let _ = self.tx.send(Msg::Set(c, Some(seen_ids)));
    }
}

/// Starts the worker: one read now, then one per genuine folder change. `callback` runs on the worker's thread, only when the count
/// differs from the one told before.
pub fn start(callback: impl Fn(DotCount) + Send + 'static) -> Dot {
    start_with_arrivals(|| false, move |ev| callback(ev.count))
}

/// Starts the zero-polling folder watcher. While `watch_arrivals()` returns true (Shell mode, where
/// Explorer is not showing banners), each genuine folder change diffs against the seen toast IDs
/// and delivers newly arrived [`Toast`]s in [`DotEvent::arrived`]. On the initial startup read,
/// existing IDs are seeded silently so old notifications never pop on boot.
pub fn start_with_arrivals(watch_arrivals: impl Fn() -> bool + Send + 'static, callback: impl Fn(DotEvent) + Send + 'static) -> Dot {
    let (tx, rx) = channel::<Msg>();
    let hint_tx = tx.clone();
    let dir = notifications_dir().filter(|d| d.is_dir());
    // (the debounce here is the folder watcher's own; the worker settles again on top of it)
    let watch = dir.as_ref().and_then(|dir| {
        crate::watch::watch_dir(dir, Duration::from_millis(300), move || {
            let _ = hint_tx.send(Msg::Hint(Instant::now()));
        })
        .map_err(|e| log::debug!("notifications: the folder cannot be watched ({e}); the dot is as fresh as the last opening"))
        .ok()
    });
    let hinted = watch.is_some();
    let spawned = std::thread::Builder::new().name("rf-toast-dot".into()).spawn(move || {
        init_mta();
        let mut last: Option<DotCount> = None;
        let mut last_read: Option<Instant> = None;
        let mut seen_ids: HashSet<u32> = HashSet::new();
        let mut seeded = false;
        // (the timer only decides WHEN; every wait below is the time it asks for, so a second hint inside the wait cannot shorten it)
        let mut timer = HintTimer::default();
        let tell = |c: DotCount, arrived: Vec<Toast>, last: &mut Option<DotCount>| {
            if *last != Some(c) || !arrived.is_empty() {
                callback(DotEvent { count: c, arrived });
                *last = Some(c);
            }
        };
        let read = |last_read: &mut Option<Instant>,
                    seen_ids: &mut HashSet<u32>,
                    seeded: &mut bool,
                    initial: bool|
         -> (Option<(DotCount, Vec<Toast>)>, Instant, bool) {
            let before = dir.as_deref().map(db_stamp);
            let want_arrivals = watch_arrivals();
            let got = if want_arrivals {
                super::listener::read_now().map(|snap| {
                    let count = DotCount { access: snap.access, count: snap.toasts.len() };
                    let next_ids: HashSet<u32> = snap.toasts.iter().map(|t| t.id).collect();
                    let arrived = if initial || !*seeded {
                        Vec::new()
                    } else {
                        let mut fresh: Vec<Toast> = snap.toasts.into_iter().filter(|t| !seen_ids.contains(&t.id)).collect();
                        // Oldest new arrival first so the banner stack orders newest at the bottom.
                        fresh.sort_by_key(|t| (t.created, t.id));
                        fresh
                    };
                    *seen_ids = next_ids;
                    *seeded = true;
                    (count, arrived)
                })
            } else {
                super::listener::count_now().map(|(access, count)| (DotCount { access, count }, Vec::new()))
            };
            let after = dir.as_deref().map(db_stamp);
            let finished = Instant::now();
            *last_read = Some(finished);
            let may_read = got.as_ref().is_some_and(|(c, _)| c.access.may_read());
            let wrote_self = may_read && matches!((before, after), (Some(a), Some(b)) if a != b);
            (got, finished, wrote_self)
        };
        let (initial, finished, wrote_self) = read(&mut last_read, &mut seen_ids, &mut seeded, true);
        let had_initial = initial.is_some();
        if let Some((c, arrived)) = initial {
            tell(c, arrived, &mut last);
        }
        log_notice("dot", timer.read_done(had_initial, finished, wrote_self));
        loop {
            let msg = match timer.due(last_read) {
                None => match rx.recv() {
                    Ok(m) => Some(m),
                    Err(_) => break,
                },
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
            };
            match msg {
                Some(Msg::Quit) => break,
                Some(Msg::Set(c, ids)) => {
                    if let Some(ids) = ids {
                        seen_ids = ids.into_iter().collect();
                        seeded = true;
                    }
                    tell(c, Vec::new(), &mut last);
                    let now = Instant::now();
                    last_read = Some(now);
                    timer.panel_told(now, c.access.may_read() && c.count > 0);
                }
                Some(Msg::Hint(at)) => timer.hint(at),
                Some(Msg::Pause(p)) => timer.set_paused(p, Instant::now()),
                None => {
                    let before = last;
                    let (got, finished, wrote_self) = read(&mut last_read, &mut seen_ids, &mut seeded, false);
                    let had_new = got.as_ref().is_some_and(|(_, a)| !a.is_empty());
                    if let Some((c, arrived)) = got {
                        tell(c, arrived, &mut last);
                    }
                    log_notice("dot", timer.read_done(last != before || had_new, finished, wrote_self));
                }
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("notifications: the dot's thread did not start: {e}");
    }
    let quit = tx.clone();
    Dot {
        tx,
        hinted,
        _watch: watch,
        _end: Subscription::new(move || {
            let _ = quit.send(Msg::Quit);
        }),
    }
}
