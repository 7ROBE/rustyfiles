//! Directory change notifications (ReadDirectoryChangesW via `notify`), debounced.
//!
//! All [`DirWatch`] instances in the process share a single multiplexed `notify::RecommendedWatcher`
//! (`notify-rs windows loop` thread) and a single `rf-watch` debounce timer thread instead of
//! spawning 2 OS threads per watched folder (cutting 20+ idle shell threads down to 2).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use parking_lot::{Condvar, Mutex};

/// Keeps the watch alive; drop to stop.
pub struct DirWatch {
    id: u64,
}

impl Drop for DirWatch {
    fn drop(&mut self) {
        if let Some(hub) = HUB.get() {
            hub.unregister(self.id);
        }
    }
}

/// What changed in a watched folder during one burst.
#[derive(Debug, Default, Clone)]
pub struct Changes {
    /// Names (directly in the folder) that were added, removed, renamed from or to, or changed.
    pub names: Vec<String>,
    /// The names can't be told (the system dropped events, too many changed, the folder itself
    /// changed): list the folder again.
    pub rescan: bool,
}

/// More changed names than this in one burst: listing the folder again is cheaper.
const MAX_NAMES: usize = 256;

/// Calls `on_change` (from a background thread) once changes in `dir` pause for `debounce`, and
/// during a burst that never pauses (files renamed in the background without end) at least every
/// `debounce` × 5, so the view never falls behind for long.
pub fn watch_dir(dir: &Path, debounce: Duration, on_change: impl Fn() + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
    watch_dir_mode(dir, RecursiveMode::NonRecursive, debounce, move |_| on_change())
}

/// Like [`watch_dir`], but watches subdirectories as well (e.g. Start Menu `Programs` folders: issue 2662).
pub fn watch_dir_tree(dir: &Path, debounce: Duration, on_change: impl Fn() + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
    watch_dir_mode(dir, RecursiveMode::Recursive, debounce, move |_| on_change())
}

/// [`watch_dir`] telling what changed: the names, or that the folder must be listed again.
pub fn watch_dir_changes(dir: &Path, debounce: Duration, on_change: impl Fn(Changes) + Send + Sync + 'static) -> anyhow::Result<DirWatch> {
    watch_dir_mode(dir, RecursiveMode::NonRecursive, debounce, on_change)
}

fn normalize_path(p: &Path) -> String {
    p.to_string_lossy().trim_start_matches(r"\\?\").trim_end_matches('\\').to_lowercase()
}

fn target_path(dir: &Path) -> PathBuf {
    // notify opens the directory without the `\\?\` prefix: past MAX_PATH that fails and the
    // view would silently stop updating. Give it the long form there.
    if dir.as_os_str().len() >= 240 {
        use std::os::windows::ffi::OsStringExt;
        let mut long = crate::wide::long_path(dir);
        long.pop(); // NUL
        PathBuf::from(std::ffi::OsString::from_wide(&long))
    } else {
        dir.to_path_buf()
    }
}

struct PendingBatch {
    first_at: Instant,
    last_at: Instant,
    changes: Changes,
    seen: HashSet<String>,
}

impl PendingBatch {
    fn new(now: Instant) -> Self {
        Self {
            first_at: now,
            last_at: now,
            changes: Changes::default(),
            seen: HashSet::new(),
        }
    }

    fn due(&self, debounce: Duration, max_wait: Duration) -> Instant {
        (self.last_at + debounce).min(self.first_at + max_wait)
    }

    fn push_name(&mut self, name: String) {
        if self.changes.rescan {
            return;
        }
        if self.seen.insert(name.clone()) {
            self.changes.names.push(name);
            if self.changes.names.len() > MAX_NAMES {
                self.changes.rescan = true;
                self.changes.names.clear();
            }
        }
    }

    fn mark_rescan(&mut self) {
        self.changes.rescan = true;
        self.changes.names.clear();
    }
}

struct WatchEntry {
    watched: String,
    watched_prefix: String,
    recursive: bool,
    debounce: Duration,
    max_wait: Duration,
    on_change: Arc<dyn Fn(Changes) + Send + Sync>,
    pending: Option<PendingBatch>,
}

struct PathRef {
    target: PathBuf,
    non_rec: usize,
    rec: usize,
}

impl PathRef {
    fn active_mode(&self) -> Option<RecursiveMode> {
        if self.rec > 0 {
            Some(RecursiveMode::Recursive)
        } else if self.non_rec > 0 {
            Some(RecursiveMode::NonRecursive)
        } else {
            None
        }
    }
}

/// Owns the underlying `notify` watcher and path refcounts. NEVER acquired by `on_notify` or
/// `debounce_loop`, so synchronous `watcher.watch()`/`unwatch()` calls can never ABBA-deadlock
/// with `notify`'s callback thread acquiring `HubState`.
struct WatcherTable {
    watcher: RecommendedWatcher,
    paths: HashMap<String, PathRef>,
}

struct HubState {
    next_id: u64,
    entries: HashMap<u64, WatchEntry>,
}

struct WatchHub {
    table: Mutex<WatcherTable>,
    state: Mutex<HubState>,
    wake: Condvar,
}

static HUB: OnceLock<Arc<WatchHub>> = OnceLock::new();

impl WatchHub {
    fn init() -> anyhow::Result<Arc<Self>> {
        let watcher = notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            if let Some(hub) = HUB.get() {
                hub.on_notify(res);
            }
        })?;
        let hub = Arc::new(Self {
            table: Mutex::new(WatcherTable {
                watcher,
                paths: HashMap::new(),
            }),
            state: Mutex::new(HubState {
                next_id: 1,
                entries: HashMap::new(),
            }),
            wake: Condvar::new(),
        });
        let bg = Arc::clone(&hub);
        std::thread::Builder::new().name("rf-watch".into()).spawn(move || bg.debounce_loop())?;
        Ok(hub)
    }

    fn on_notify(&self, res: notify::Result<notify::Event>) {
        let now = Instant::now();
        let mut st = self.state.lock();
        let mut woke = false;
        match res {
            Ok(ev) => {
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    return;
                }
                if ev.need_rescan() || ev.paths.is_empty() {
                    for entry in st.entries.values_mut() {
                        let batch = entry.pending.get_or_insert_with(|| PendingBatch::new(now));
                        batch.last_at = now;
                        batch.mark_rescan();
                        woke = true;
                    }
                } else {
                    let norm_paths: Vec<(String, Option<String>, Option<String>)> = ev
                        .paths
                        .iter()
                        .map(|p| {
                            let full = normalize_path(p);
                            let parent = p.parent().map(normalize_path);
                            let name = p.file_name().and_then(|n| n.to_str()).map(|s| s.to_string());
                            (full, parent, name)
                        })
                        .collect();

                    for entry in st.entries.values_mut() {
                        for (full, parent, name) in &norm_paths {
                            let is_direct_child = parent.as_deref() == Some(entry.watched.as_str());
                            let is_self = full.as_str() == entry.watched.as_str();
                            let is_descendant = entry.recursive && full.starts_with(&entry.watched_prefix);
                            if !is_direct_child && !is_self && !is_descendant {
                                continue;
                            }
                            let batch = entry.pending.get_or_insert_with(|| PendingBatch::new(now));
                            batch.last_at = now;
                            if is_direct_child {
                                if let Some(n) = name {
                                    batch.push_name(n.clone());
                                } else {
                                    batch.mark_rescan();
                                }
                            } else {
                                batch.mark_rescan();
                            }
                            woke = true;
                        }
                    }
                }
            }
            Err(_) => {
                for entry in st.entries.values_mut() {
                    let batch = entry.pending.get_or_insert_with(|| PendingBatch::new(now));
                    batch.last_at = now;
                    batch.mark_rescan();
                    woke = true;
                }
            }
        }
        if woke {
            self.wake.notify_one();
        }
    }

    fn register(
        &self,
        dir: &Path,
        mode: RecursiveMode,
        debounce: Duration,
        on_change: Arc<dyn Fn(Changes) + Send + Sync>,
    ) -> anyhow::Result<u64> {
        let watched = normalize_path(dir);
        let watched_prefix = format!("{watched}\\");
        let target = target_path(dir);
        let recursive = matches!(mode, RecursiveMode::Recursive);

        // Lock `table` FIRST and never while holding `state` so `notify` callbacks cannot deadlock.
        {
            let mut tbl = self.table.lock();
            let prev_mode = tbl.paths.get(&watched).and_then(PathRef::active_mode);
            let next_mode = if recursive || matches!(prev_mode, Some(RecursiveMode::Recursive)) {
                RecursiveMode::Recursive
            } else {
                RecursiveMode::NonRecursive
            };

            if prev_mode != Some(next_mode) {
                if let Some(old_target) = tbl.paths.get(&watched).map(|r| r.target.clone()) {
                    let _ = tbl.watcher.unwatch(&old_target);
                }
                tbl.watcher.watch(&target, next_mode)?;
            }

            let pref = tbl.paths.entry(watched.clone()).or_insert_with(|| PathRef {
                target,
                non_rec: 0,
                rec: 0,
            });
            if recursive {
                pref.rec += 1;
            } else {
                pref.non_rec += 1;
            }
        }

        let mut st = self.state.lock();
        let id = st.next_id;
        st.next_id += 1;
        st.entries.insert(
            id,
            WatchEntry {
                watched,
                watched_prefix,
                recursive,
                debounce,
                max_wait: debounce * 5,
                on_change,
                pending: None,
            },
        );
        Ok(id)
    }

    fn unregister(&self, id: u64) {
        let Some((key, recursive)) = ({
            let mut st = self.state.lock();
            st.entries.remove(&id).map(|e| (e.watched, e.recursive))
        }) else {
            return;
        };

        let mut tbl = self.table.lock();
        let old_mode = tbl.paths.get(&key).and_then(PathRef::active_mode);
        let Some(pref) = tbl.paths.get_mut(&key) else { return };
        if recursive {
            pref.rec = pref.rec.saturating_sub(1);
        } else {
            pref.non_rec = pref.non_rec.saturating_sub(1);
        }
        let new_mode = pref.active_mode();
        let target = pref.target.clone();
        if new_mode.is_none() {
            tbl.paths.remove(&key);
            let _ = tbl.watcher.unwatch(&target);
        } else if old_mode != new_mode {
            let _ = tbl.watcher.unwatch(&target);
            if let Some(m) = new_mode {
                let _ = tbl.watcher.watch(&target, m);
            }
        }
    }

    fn debounce_loop(&self) {
        let mut st = self.state.lock();
        loop {
            let now = Instant::now();
            let mut ready: Vec<(Arc<dyn Fn(Changes) + Send + Sync>, Changes)> = Vec::new();
            let mut next_due: Option<Instant> = None;

            for entry in st.entries.values_mut() {
                if let Some(batch) = entry.pending.as_ref() {
                    let due = batch.due(entry.debounce, entry.max_wait);
                    if now >= due {
                        let mut b = entry.pending.take().unwrap();
                        if b.changes.rescan {
                            b.changes.names.clear();
                        }
                        ready.push((Arc::clone(&entry.on_change), b.changes));
                    } else {
                        next_due = Some(next_due.map_or(due, |cur| cur.min(due)));
                    }
                }
            }

            if !ready.is_empty() {
                // Release the mutex before running user callbacks so re-entrant DirWatch drops
                // or slow callbacks never deadlock or stall event ingestion.
                parking_lot::MutexGuard::unlocked(&mut st, || {
                    for (cb, ch) in ready {
                        cb(ch);
                    }
                });
                continue;
            }

            match next_due {
                Some(deadline) => {
                    self.wake.wait_until(&mut st, deadline);
                }
                None => {
                    self.wake.wait(&mut st);
                }
            }
        }
    }
}

fn watch_dir_mode(
    dir: &Path,
    mode: RecursiveMode,
    debounce: Duration,
    on_change: impl Fn(Changes) + Send + Sync + 'static,
) -> anyhow::Result<DirWatch> {
    let hub = match HUB.get() {
        Some(h) => Arc::clone(h),
        None => {
            let created = WatchHub::init()?;
            match HUB.set(Arc::clone(&created)) {
                Ok(()) => created,
                Err(_) => Arc::clone(HUB.get().unwrap()),
            }
        }
    };
    let id = hub.register(dir, mode, debounce, Arc::new(on_change))?;
    Ok(DirWatch { id })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    /// The changed names come with the report: an added, a renamed and a deleted file.
    #[test]
    fn reports_the_changed_names() {
        let dir = std::env::temp_dir().join(format!("rf-watch-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("eski.txt"), b"x").unwrap();
        std::fs::write(dir.join("silinecek.txt"), b"x").unwrap();
        let got = Arc::new(std::sync::Mutex::new(Vec::<Changes>::new()));
        let g2 = got.clone();
        let _w = watch_dir_changes(&dir, Duration::from_millis(100), move |c| g2.lock().unwrap().push(c)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        std::fs::write(dir.join("yeni şarkı.txt"), b"x").unwrap();
        std::fs::rename(dir.join("eski.txt"), dir.join("Yeni Ad.txt")).unwrap();
        std::fs::remove_file(dir.join("silinecek.txt")).unwrap();
        let start = Instant::now();
        let mut names = std::collections::BTreeSet::new();
        while start.elapsed() < Duration::from_secs(3) {
            for c in got.lock().unwrap().iter() {
                assert!(!c.rescan, "{c:?}");
                names.extend(c.names.iter().cloned());
            }
            if names.len() >= 4 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let want: std::collections::BTreeSet<String> = ["yeni şarkı.txt", "eski.txt", "Yeni Ad.txt", "silinecek.txt"].iter().map(|s| s.to_string()).collect();
        assert_eq!(names, want);
        // and each reads back as listed: present or gone
        assert!(crate::stat_entry(&dir, "Yeni Ad.txt").unwrap().is_some());
        assert!(crate::stat_entry(&dir, "silinecek.txt").unwrap().is_none());
        assert_eq!(&*crate::stat_entry(&dir, "yeni ad.txt").unwrap().unwrap().name, "Yeni Ad.txt");
        drop(_w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_burst_without_pause_still_reports() {
        let dir = std::env::temp_dir().join(format!("rf-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let last_call = Arc::new(std::sync::Mutex::new(None::<Instant>));
        let (c2, l2) = (calls.clone(), last_call.clone());
        let _w = watch_dir(&dir, Duration::from_millis(150), move || {
            c2.fetch_add(1, Ordering::Relaxed);
            *l2.lock().unwrap() = Some(Instant::now());
        })
        .unwrap();
        // a change every 30 ms for 2 s: never 150 ms of quiet
        let start = Instant::now();
        let mut i = 0;
        let mut last_write = start;
        while start.elapsed() < Duration::from_secs(2) {
            std::fs::write(dir.join(format!("f{}.txt", i % 50)), format!("{i}")).unwrap();
            last_write = Instant::now();
            i += 1;
            std::thread::sleep(Duration::from_millis(30));
        }
        let during = calls.load(Ordering::Relaxed);
        assert!(during >= 2, "reported {during} times during a 2 s burst");
        // and the burst's last change is reported once it settles. (Not "one more report after the burst": the report that
        // max_wait forces may fall in the burst's last 30 ms and already hold its last change; then no other comes.)
        std::thread::sleep(Duration::from_millis(400));
        let last = last_call.lock().unwrap().expect("reported");
        assert!(last > last_write, "the burst's last change was not reported");
        drop(_w);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multiple_watches_on_same_dir_survive_sibling_drop() {
        let dir = std::env::temp_dir().join(format!("rf-watch-shared-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hits_a = Arc::new(AtomicUsize::new(0));
        let hits_b = Arc::new(AtomicUsize::new(0));
        let a2 = hits_a.clone();
        let b2 = hits_b.clone();
        let w_a = watch_dir(&dir, Duration::from_millis(80), move || {
            a2.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        let w_b = watch_dir_tree(&dir, Duration::from_millis(80), move || {
            b2.fetch_add(1, Ordering::Relaxed);
        })
        .unwrap();
        // Drop the recursive watch: the non-recursive watch must stay alive and keep reporting.
        drop(w_b);
        std::thread::sleep(Duration::from_millis(80));
        std::fs::write(dir.join("still-watched.txt"), b"ok").unwrap();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) && hits_a.load(Ordering::Relaxed) == 0 {
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(hits_a.load(Ordering::Relaxed) >= 1, "remaining sibling watch must still fire after first drops");
        drop(w_a);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
