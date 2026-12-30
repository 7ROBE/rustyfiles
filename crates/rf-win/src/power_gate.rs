//! Zero-thread process-wide display-sleep / session-lock / system-suspend gate (`rf-win`).
//!
//! Updated directly from existing Win32 message-loop windows (`dock/system.rs` via
//! `RegisterPowerSettingNotification(GUID_CONSOLE_DISPLAY_STATE)`, `WM_POWERBROADCAST`, and
//! `WTSRegisterSessionNotification` / `WM_WTSSESSION_CHANGE`) so background timers and watchers
//! can skip redundant work with a single lock-free `AtomicBool` load when monitors sleep or the
//! user locks the workstation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Raw sleep reasons tracked independently so an unlock while the monitor is still off (or display
/// wake before unlock) never falsely wakes background work.
static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
static SESSION_LOCKED: AtomicBool = AtomicBool::new(false);
static SYSTEM_SUSPENDED: AtomicBool = AtomicBool::new(false);
static SLEEPING: AtomicBool = AtomicBool::new(false);

type Callback = Box<dyn Fn(bool) + Send + Sync + 'static>;
static LISTENERS: OnceLock<Mutex<Vec<Callback>>> = OnceLock::new();

/// Pure state helper combining display power, session lock, and system suspend into one sleep flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SleepReasons {
    pub display_off: bool,
    pub session_locked: bool,
    pub system_suspended: bool,
}

impl SleepReasons {
    pub const fn is_sleeping(self) -> bool {
        self.display_off || self.session_locked || self.system_suspended
    }
}

/// Returns `true` while displays are powered off, the Windows session is locked (`Win+L`), or
/// the system is suspended. Single relaxed atomic read — safe to call anywhere.
#[inline]
pub fn is_sleeping() -> bool {
    SLEEPING.load(Ordering::Relaxed)
}

/// Returns the individual active sleep reasons.
pub fn reasons() -> SleepReasons {
    SleepReasons {
        display_off: DISPLAY_OFF.load(Ordering::Relaxed),
        session_locked: SESSION_LOCKED.load(Ordering::Relaxed),
        system_suspended: SYSTEM_SUSPENDED.load(Ordering::Relaxed),
    }
}

/// Registers a callback invoked on transitions of [`is_sleeping`].
pub fn subscribe(cb: impl Fn(bool) + Send + Sync + 'static) {
    let list = LISTENERS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut guard) = list.lock() {
        guard.push(Box::new(cb));
    }
}

fn recompute_and_notify() {
    let next = reasons().is_sleeping();
    let prev = SLEEPING.swap(next, Ordering::AcqRel);
    if prev != next {
        log::info!(
            "power_gate: {} (display_off={}, session_locked={}, suspended={})",
            if next { "entering sleep gate" } else { "waking from sleep gate" },
            DISPLAY_OFF.load(Ordering::Relaxed),
            SESSION_LOCKED.load(Ordering::Relaxed),
            SYSTEM_SUSPENDED.load(Ordering::Relaxed),
        );
        if let Some(list) = LISTENERS.get()
            && let Ok(guard) = list.lock()
        {
            for cb in guard.iter() {
                cb(next);
            }
        }
    }
}

pub fn set_display_off(off: bool) {
    if DISPLAY_OFF.swap(off, Ordering::AcqRel) != off {
        recompute_and_notify();
    }
}

pub fn set_session_locked(locked: bool) {
    if SESSION_LOCKED.swap(locked, Ordering::AcqRel) != locked {
        recompute_and_notify();
    }
}

pub fn set_system_suspended(suspended: bool) {
    if SYSTEM_SUSPENDED.swap(suspended, Ordering::AcqRel) != suspended {
        recompute_and_notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combined_sleep_reasons_only_wake_when_all_clear() {
        let mut r = SleepReasons::default();
        assert!(!r.is_sleeping());

        r.display_off = true;
        assert!(r.is_sleeping());

        r.session_locked = true;
        assert!(r.is_sleeping());

        r.display_off = false;
        assert!(r.is_sleeping(), "still locked");

        r.session_locked = false;
        assert!(!r.is_sleeping());

        r.system_suspended = true;
        assert!(r.is_sleeping());
    }
}
