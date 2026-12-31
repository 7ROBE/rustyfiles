//! The Dock checks the count when Windows shows or moves a banner or reports a change to the notification folder.
//! Both signals share one timer. The open panel reads the list itself, so the worker pauses until it closes.
//! Windows does not guarantee a folder change for every notification. A silent notification can still go unnoticed.
//!
//! Only a COUNT is kept: the notifications read for it are dropped on the spot, with their texts.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime};

use super::db::RichToast;
use super::{Access, HintNotice, HintTimer};
use crate::sysstatus::{Hub, Subscription, init_mta};
use crate::watch::DirWatch;

/// Fast settle window for zero-write SQLite arrival detection in Shell mode (~100 ms total latency).
const ARRIVAL_SETTLE: Duration = Duration::from_millis(80);
/// Gentle minimum spacing between consecutive read-only SQLite probes during large bursts.
const ARRIVAL_MIN_GAP: Duration = Duration::from_millis(150);

/// What the dot knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DotCount {
    pub access: Access,
    pub count: usize,
}

#[derive(Clone, Debug)]
pub struct DotEvent {
    pub count: DotCount,
    pub arrived: Vec<RichToast>,
}

static BANNERS: LazyLock<Hub<Instant>> = LazyLock::new(Hub::new);

pub(crate) fn banner_shown() {
    BANNERS.publish(Instant::now());
}

enum Msg {
    Banner(Instant),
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
    _banners: Subscription,
    _watch: Option<DirWatch>,
    _end: Subscription,
}

impl Dot {
    /// Whether the folder is being watched.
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

/// Starts the worker: one read now, then one per burst of banners or folder changes. `callback` runs on the worker's thread, only when the count
/// differs from the one told before.
pub fn start(callback: impl Fn(DotCount) + Send + 'static) -> Dot {
    start_with_arrivals(|| false, move |ev| callback(ev.count))
}

/// Starts the zero-polling folder watcher. While `watch_arrivals()` returns true (Shell mode, where
/// Explorer is replaced and our Fluent banners take over), each folder change probes `wpndatabase.db`
/// in read-only mode (`winsqlite3.dll`) with zero writes and delivers newly arrived [`RichToast`]s
/// in ~100 ms. On startup, the current max ID is seeded silently so old notifications never pop on boot.
pub fn start_with_arrivals(watch_arrivals: impl Fn() -> bool + Send + 'static, callback: impl Fn(DotEvent) + Send + 'static) -> Dot {
    let (tx, rx) = channel::<Msg>();
    let banner_tx = tx.clone();
    let started = Instant::now();
    let banners = BANNERS.subscribe(move |&at| {
        // The first read already covers any banner the hub remembers from before this worker started.
        if at >= started {
            let _ = banner_tx.send(Msg::Banner(at));
        }
    });
    let hint_tx = tx.clone();
    let dir = notifications_dir().filter(|d| d.is_dir());
    let watch = dir.as_ref().and_then(|dir| {
        crate::watch::watch_dir(dir, Duration::from_millis(100), move || {
            let _ = hint_tx.send(Msg::Hint(Instant::now()));
        })
        .map_err(|e| log::debug!("notifications: the folder cannot be watched ({e}); banners and the panel can still update the count"))
        .ok()
    });
    let hinted = watch.is_some();
    let spawned = std::thread::Builder::new().name("rf-toast-dot".into()).spawn(move || {
        init_mta();
        let mut last: Option<DotCount> = None;
        let mut last_read: Option<Instant>;
        let mut last_max_id: u32 = 0;
        let mut seeded = false;
        let mut paused = false;
        let mut arrival_due: Option<Instant> = None;
        let mut last_arrival_probe: Option<Instant> = None;
        // Timer used for Beside-mode WinRT `count_now` fallback (with build-26300 echo suppression).
        let mut timer = HintTimer::default();

        let tell = |c: DotCount, arrived: Vec<RichToast>, last: &mut Option<DotCount>| {
            if *last != Some(c) || !arrived.is_empty() {
                callback(DotEvent { count: c, arrived });
                *last = Some(c);
            }
        };

        // Initial seed: prefer zero-write SQLite status when access is granted so boot never
        // triggers a WinRT `GetNotificationsAsync` DB rewrite storm on build 26300.
        let mut access = super::listener::access_now();
        if access.may_read() {
            if let Some(st) = super::db::status_now() {
                last_max_id = st.max_id;
                seeded = true;
                tell(DotCount { access, count: st.count }, Vec::new(), &mut last);
                last_read = Some(Instant::now());
            } else {
                let before = dir.as_deref().map(db_stamp);
                let got = super::listener::count_now().map(|(a, n)| DotCount { access: a, count: n });
                let after = dir.as_deref().map(db_stamp);
                let finished = Instant::now();
                last_read = Some(finished);
                let wrote_self = got.is_some_and(|c| c.access.may_read()) && matches!((before, after), (Some(a), Some(b)) if a != b);
                if let Some(c) = got {
                    access = c.access;
                    tell(c, Vec::new(), &mut last);
                }
                log_notice("dot", timer.read_done(got.is_some(), finished, wrote_self));
            }
        } else {
            tell(DotCount { access, count: 0 }, Vec::new(), &mut last);
            last_read = Some(Instant::now());
        }

        loop {
            let next_deadline = if watch_arrivals() {
                arrival_due
            } else {
                timer.due(last_read)
            };
            let msg = match next_deadline {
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
                    access = c.access;
                    if let Some(ids) = ids {
                        if let Some(max_seen) = ids.into_iter().max() {
                            last_max_id = last_max_id.max(max_seen);
                        }
                        seeded = true;
                    }
                    tell(c, Vec::new(), &mut last);
                    let now = Instant::now();
                    last_read = Some(now);
                    timer.panel_told(now, c.access.may_read() && c.count > 0);
                }
                Some(Msg::Banner(at)) => {
                    if watch_arrivals() {
                        if !paused {
                            let earliest = last_arrival_probe.map_or(at, |p| p + ARRIVAL_MIN_GAP);
                            let target = (at + ARRIVAL_SETTLE).max(earliest);
                            arrival_due = Some(arrival_due.map_or(target, |prev| prev.min(target)));
                        }
                    } else {
                        timer.banner(at);
                    }
                }
                Some(Msg::Hint(at)) => {
                    if watch_arrivals() {
                        if !paused {
                            let earliest = last_arrival_probe.map_or(at, |p| p + ARRIVAL_MIN_GAP);
                            let target = (at + ARRIVAL_SETTLE).max(earliest);
                            arrival_due = Some(arrival_due.map_or(target, |prev| prev.min(target)));
                        }
                    } else {
                        timer.hint(at);
                    }
                }
                Some(Msg::Pause(p)) => {
                    paused = p;
                    if p {
                        arrival_due = None;
                    } else if watch_arrivals() && access.may_read() {
                        if let Some(st) = super::db::status_now() {
                            last_max_id = last_max_id.max(st.max_id);
                            seeded = true;
                            tell(DotCount { access, count: st.count }, Vec::new(), &mut last);
                        }
                    }
                    timer.set_paused(p, Instant::now());
                }
                None => {
                    if watch_arrivals() {
                        arrival_due = None;
                        if paused {
                            continue;
                        }
                        let now = Instant::now();
                        last_arrival_probe = Some(now);
                        if !access.may_read() {
                            access = super::listener::access_now();
                        }
                        if !access.may_read() {
                            tell(DotCount { access, count: 0 }, Vec::new(), &mut last);
                            continue;
                        }
                        if !seeded {
                            if let Some(st) = super::db::status_now() {
                                last_max_id = st.max_id;
                                seeded = true;
                                tell(DotCount { access, count: st.count }, Vec::new(), &mut last);
                            }
                            continue;
                        }
                        if let Some(poll) = super::db::poll_since(last_max_id) {
                            last_max_id = last_max_id.max(poll.status.max_id);
                            tell(DotCount { access, count: poll.status.count }, poll.arrived, &mut last);
                        }
                    } else {
                        let before = last;
                        let stamp_before = dir.as_deref().map(db_stamp);
                        let got = super::listener::count_now().map(|(a, n)| DotCount { access: a, count: n });
                        let stamp_after = dir.as_deref().map(db_stamp);
                        let finished = Instant::now();
                        last_read = Some(finished);
                        let may_read = got.is_some_and(|c| c.access.may_read());
                        let wrote_self = may_read && matches!((stamp_before, stamp_after), (Some(a), Some(b)) if a != b);
                        if let Some(c) = got {
                            access = c.access;
                            tell(c, Vec::new(), &mut last);
                        }
                        log_notice("dot", timer.read_done(last != before, finished, wrote_self));
                    }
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
        _banners: banners,
        _watch: watch,
        _end: Subscription::new(move || {
            let _ = quit.send(Msg::Quit);
        }),
    }
}
