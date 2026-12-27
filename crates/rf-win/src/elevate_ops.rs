//! Pure-Rust bridge for elevated protected-folder file operations (`Program Files`, `C:\Windows`,
//! `ProgramData`) so `fileops`, `fastcopy`, `fastdelete`, and `fastrecycle` never need Explorer's
//! `IFileOperation` when an operation hits `AccessDenied`.
//!
//! The concrete runner (backed by `rf-elevate`'s `rustyfiles-elevated.exe`) is registered once by
//! `rf-app` at startup via [`set_handler`], keeping `rf-win` free of direct `rf-elevate` coupling
//! and allowing unit tests to inject deterministic mock handlers without UAC prompts.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;

/// Mirrors Settings → `fileops_elevate_reuse_session`:
/// - `false` (default, Windows Explorer style): prompt UAC per operation (`run-op`).
/// - `true`: reuse the active Admin Helper scheduled-task session over its named pipe (no repeated
///   UAC), falling back to per-operation UAC when the helper task is off or older than v11.
pub static REUSE_SESSION: AtomicBool = AtomicBool::new(false);

/// A scoped local file operation requiring administrator rights.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevOp {
    Mkdir(PathBuf),
    Mkfile(PathBuf),
    Rename { from: PathBuf, to: PathBuf },
    Delete(Vec<PathBuf>),
    Copy(Vec<(PathBuf, PathBuf)>),
    Move(Vec<(PathBuf, PathBuf)>),
    SetDacl { path: PathBuf, sddl: String, protected: bool },
    TakeOwnership { path: PathBuf, owner_sid: String },
    ShareAdd { path: PathBuf, name: String, remark: String, read_only: bool },
    ShareDel { name: String },
}

/// Outcome of requesting an elevated file operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevOutcome {
    /// Completed with administrator rights.
    Done,
    /// The user declined UAC or the helper's confirmation prompt (treat as cancelled).
    Declined,
    /// No handler is registered or the helper binary is unavailable.
    Unavailable,
    /// The elevated operation ran and failed with this message.
    Failed(String),
}

pub type Handler = Arc<dyn Fn(ElevOp, bool) -> ElevOutcome + Send + Sync>;

static HANDLER: RwLock<Option<Handler>> = RwLock::new(None);

/// Registers the process-wide elevated file-op handler (called once at `rf-app` startup).
pub fn set_handler(handler: Handler) {
    *HANDLER.write() = Some(handler);
}

/// Executes `op` through the registered handler using the current [`REUSE_SESSION`] policy.
pub fn run(op: ElevOp) -> ElevOutcome {
    let handler = HANDLER.read().clone();
    match handler {
        Some(h) => h(op, REUSE_SESSION.load(Ordering::Relaxed)),
        None => ElevOutcome::Unavailable,
    }
}

/// Whether `err` indicates missing write/delete permissions (`ERROR_ACCESS_DENIED = 5` or
/// `ERROR_PRIVILEGE_NOT_HELD = 1314`) that elevation can resolve.
pub fn is_permission_denied(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(5 | 1314))
}

/// Same check for a Win32/COM `windows_core::Error` (`ERROR_ACCESS_DENIED = 0x80070005` / `5` or
/// `ERROR_PRIVILEGE_NOT_HELD = 0x80070522` / `1314`).
pub fn is_win_permission_denied(err: &windows_core::Error) -> bool {
    let raw = err.code().0 as u32;
    matches!(raw, 5 | 1314 | 0x8007_0005 | 0x8007_0522)
}

/// Whether `err` indicates another process holds the file open (`ERROR_SHARING_VIOLATION = 32` or
/// `ERROR_LOCK_VIOLATION = 33`).
pub fn is_in_use(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(32 | 33))
}

/// Scoped test guard that installs a temporary handler and restores the previous one on drop.
#[cfg(test)]
pub(crate) fn with_test_handler<R>(handler: Handler, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<Handler>);
    impl Drop for Reset {
        fn drop(&mut self) {
            *HANDLER.write() = self.0.take();
        }
    }
    let prev = HANDLER.write().replace(handler);
    let _reset = Reset(prev);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_and_in_use_errors_are_classified_distinctly() {
        assert!(is_permission_denied(&std::io::Error::from_raw_os_error(5)));
        assert!(is_permission_denied(&std::io::Error::from_raw_os_error(1314)));
        assert!(!is_permission_denied(&std::io::Error::from_raw_os_error(32)));
        assert!(is_in_use(&std::io::Error::from_raw_os_error(32)));
        assert!(is_in_use(&std::io::Error::from_raw_os_error(33)));
        assert!(!is_in_use(&std::io::Error::from_raw_os_error(5)));
    }

    #[test]
    fn handler_receives_operation_and_reuse_session_flag() {
        let seen = Arc::new(parking_lot::Mutex::new(Vec::<(ElevOp, bool)>::new()));
        let seen2 = seen.clone();
        let prev_reuse = REUSE_SESSION.swap(true, Ordering::Relaxed);
        let outcome = with_test_handler(
            Arc::new(move |op, reuse| {
                seen2.lock().push((op, reuse));
                ElevOutcome::Done
            }),
            || run(ElevOp::Mkdir(PathBuf::from(r"C:\Program Files\TestDir"))),
        );
        REUSE_SESSION.store(prev_reuse, Ordering::Relaxed);
        assert_eq!(outcome, ElevOutcome::Done);
        let seen = seen.lock();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0], (ElevOp::Mkdir(PathBuf::from(r"C:\Program Files\TestDir")), true));
    }
}
