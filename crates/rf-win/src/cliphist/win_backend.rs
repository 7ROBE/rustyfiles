//! Windows native Clipboard History backend (`Windows.ApplicationModel.DataTransfer.Clipboard`).
//!
//! Reads, deletes, clears, and watches Windows' persistent Clipboard History service (`cbdhsvc`)
//! directly via WinRT so clipboard history survives RustyFiles restarts and updates, while keeping
//! full zero-polling push notifications (`Clipboard::HistoryChanged`).
//!
//! `Windows.ApplicationModel.DataTransfer.Clipboard` is a single-threaded WinRT class (activating
//! it from MTA returns `RO_E_MULTITHREADED_NOTSUPPORTED = 0x8000001D`), and its `HistoryChanged`
//! events dispatch through an STA message pump. All WinRT calls therefore marshal onto a dedicated
//! lazy-started STA thread (`rf-winclip-sta`) with a message-only window (`HWND_MESSAGE`) that
//! sleeps in `GetMessageW` at 0% CPU between events.
//!
//! PRIVACY: Never logs clipboard text, image bytes, or item payloads (verified by `cliphist::scans`).

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use rf_core::cliphist::{Kept, Limits};
use windows::ApplicationModel::DataTransfer::{
    Clipboard, ClipboardHistoryChangedEventArgs, ClipboardHistoryItemsResultStatus, StandardDataFormats,
};
use windows::Foundation::EventHandler;
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, PostMessageW,
    RegisterClassExW, TranslateMessage, WM_APP, WNDCLASSEXW,
};
use windows::core::{IInspectable, w};

const EPOCH_DIFF_TICKS: i64 = 116_444_736_000_000_000;
const WM_RUN: u32 = WM_APP + 1;

type StaJob = Box<dyn FnOnce() + Send>;

struct WinClipSta {
    hwnd: AtomicIsize,
    queue: Mutex<VecDeque<StaJob>>,
}

static WINCLIP_STA: OnceLock<WinClipSta> = OnceLock::new();

thread_local! {
    static ON_WINCLIP_STA: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "system" fn sta_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_RUN {
        if let Some(sta) = WINCLIP_STA.get() {
            loop {
                let job = sta.queue.lock().pop_front();
                match job {
                    Some(j) => j(),
                    None => break,
                }
            }
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn sta() -> &'static WinClipSta {
    WINCLIP_STA.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<isize>();
        let _ = std::thread::Builder::new().name("rf-winclip-sta".into()).spawn(move || unsafe {
            ON_WINCLIP_STA.with(|c| c.set(true));
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let class = w!("RustyFilesWinClipSta");
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(sta_wndproc),
                hInstance: hinst.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            let hwnd = CreateWindowExW(
                Default::default(),
                class,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(hinst.into()),
                None,
            )
            .map(|h| h.0 as isize)
            .unwrap_or(0);
            let _ = tx.send(hwnd);
            if hwnd == 0 {
                return;
            }
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        });
        let hwnd = rx.recv().unwrap_or(0);
        WinClipSta { hwnd: AtomicIsize::new(hwnd), queue: Mutex::new(VecDeque::new()) }
    })
}

fn post_on_sta(job: impl FnOnce() + Send + 'static) {
    if ON_WINCLIP_STA.with(|c| c.get()) {
        job();
        return;
    }
    let s = sta();
    let hwnd = s.hwnd.load(Ordering::Acquire);
    if hwnd == 0 {
        return;
    }
    s.queue.lock().push_back(Box::new(job));
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_RUN, WPARAM(0), LPARAM(0));
    }
}

fn call_on_sta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if ON_WINCLIP_STA.with(|c| c.get()) {
        return Some(f());
    }
    let s = sta();
    let hwnd = s.hwnd.load(Ordering::Acquire);
    if hwnd == 0 {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel::<T>();
    s.queue.lock().push_back(Box::new(move || {
        let _ = tx.send(f());
    }));
    unsafe {
        let _ = PostMessageW(Some(HWND(hwnd as *mut _)), WM_RUN, WPARAM(0), LPARAM(0));
    }
    rx.recv().ok()
}

/// One entry fetched from Windows' native Clipboard History service.
#[derive(Clone)]
pub struct WinHistoryItem {
    /// Windows' stable `ClipboardHistoryItem.Id` string (used for delete / promote).
    pub win_id: String,
    pub kept: Kept,
    pub at_ms: u64,
}

impl std::fmt::Debug for WinHistoryItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "WinHistoryItem {{ id_len: {}, at_ms: {} }}", self.win_id.len(), self.at_ms)
    }
}

/// Converts Windows `DateTime.UniversalTime` (100 ns ticks since 1601-01-01 UTC) to Unix milliseconds.
pub fn unix_ms_from_ticks(ticks: i64) -> u64 {
    if ticks <= EPOCH_DIFF_TICKS {
        0
    } else {
        ((ticks - EPOCH_DIFF_TICKS) / 10_000) as u64
    }
}

/// Normalizes raw image stream bytes from WinRT `DataPackageView::GetBitmapAsync` (PNG, BMP with
/// 14-byte `BITMAPFILEHEADER`, or raw DIB) into [`Kept::Image`]. Pure.
pub fn decode_stream_image(buf: Vec<u8>) -> Option<Kept> {
    if buf.len() >= 8 && buf[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some(Kept::Image { png_or_dib: buf, is_png: true });
    }
    if buf.len() >= 54 && &buf[..2] == b"BM" {
        return Some(Kept::Image { png_or_dib: buf[14..].to_vec(), is_png: false });
    }
    if buf.len() >= 40 {
        let hdr = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
        if matches!(hdr, 40 | 52 | 56 | 108 | 124) {
            return Some(Kept::Image { png_or_dib: buf, is_png: false });
        }
    }
    None
}

/// Whether Windows' system Clipboard History setting is currently turned on.
pub fn is_enabled() -> bool {
    call_on_sta(|| Clipboard::IsHistoryEnabled().unwrap_or(false)).unwrap_or(false)
}

/// Reads all items currently persisted in Windows' Clipboard History (newest first), bounded by
/// `limits`. Blocking WinRT call — run off the UI thread.
pub fn read_history(limits: Limits) -> Vec<WinHistoryItem> {
    call_on_sta(move || read_history_sta(limits)).unwrap_or_default()
}

fn read_history_sta(limits: Limits) -> Vec<WinHistoryItem> {
    if !Clipboard::IsHistoryEnabled().unwrap_or(false) {
        return Vec::new();
    }
    let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
        return Vec::new();
    };
    let Ok(res) = op.join() else {
        return Vec::new();
    };
    if res.Status().ok() != Some(ClipboardHistoryItemsResultStatus::Success) {
        return Vec::new();
    }
    let Ok(items) = res.Items() else {
        return Vec::new();
    };
    let count = items.Size().unwrap_or(0) as usize;
    let text_fmt = StandardDataFormats::Text().ok();
    let bitmap_fmt = StandardDataFormats::Bitmap().ok();

    let mut out = Vec::with_capacity(count.min(limits.max_entries));
    let mut total_bytes = 0usize;

    for i in 0..count {
        if out.len() >= limits.max_entries {
            break;
        }
        let Ok(item) = items.GetAt(i as u32) else {
            continue;
        };
        let Ok(win_id) = item.Id().map(|s| s.to_string()) else {
            continue;
        };
        if win_id.is_empty() {
            continue;
        }
        let at_ms = item.Timestamp().map(|ts| unix_ms_from_ticks(ts.UniversalTime)).unwrap_or(0);
        let Ok(view) = item.Content() else {
            continue;
        };

        let mut picked: Option<Kept> = None;
        if let Some(ref fmt) = text_fmt
            && view.Contains(fmt).unwrap_or(false)
            && let Ok(t_op) = view.GetTextAsync()
            && let Ok(s) = t_op.join()
        {
            let val = s.to_string();
            if !val.trim().is_empty() && val.len() <= limits.max_text_bytes {
                picked = Some(Kept::Text(val));
            }
        }
        if picked.is_none()
            && let Some(ref fmt) = bitmap_fmt
            && view.Contains(fmt).unwrap_or(false)
            && let Ok(b_op) = view.GetBitmapAsync()
            && let Ok(stream_ref) = b_op.join()
            && let Ok(s_op) = stream_ref.OpenReadAsync()
            && let Ok(stream) = s_op.join()
        {
            let sz = stream.Size().unwrap_or(0);
            if sz > 0
                && (sz as usize) <= limits.max_image_bytes
                && let Ok(reader) = DataReader::CreateDataReader(&stream)
                && let Ok(l_op) = reader.LoadAsync(sz as u32)
                && let Ok(loaded) = l_op.join()
                && loaded > 0
            {
                let mut raw = vec![0u8; loaded as usize];
                if reader.ReadBytes(&mut raw).is_ok() {
                    picked = decode_stream_image(raw);
                }
                let _ = reader.DetachStream();
            }
        }

        if let Some(k) = picked {
            let sz = k.size();
            if total_bytes.saturating_add(sz) <= limits.max_total_bytes {
                total_bytes += sz;
                out.push(WinHistoryItem { win_id, kept: k, at_ms });
            }
        }
    }
    out
}

/// Deletes one entry from Windows' native Clipboard History by its `ClipboardHistoryItem.Id`.
pub fn delete_item(win_id: &str) -> bool {
    if win_id.is_empty() {
        return false;
    }
    let needle = win_id.to_string();
    call_on_sta(move || {
        let Ok(op) = Clipboard::GetHistoryItemsAsync() else {
            return false;
        };
        let Ok(res) = op.join() else {
            return false;
        };
        let Ok(items) = res.Items() else {
            return false;
        };
        let count = items.Size().unwrap_or(0);
        for i in 0..count {
            if let Ok(item) = items.GetAt(i)
                && item.Id().is_ok_and(|id| id.to_string() == needle)
            {
                return Clipboard::DeleteItemFromHistory(&item).unwrap_or(false);
            }
        }
        false
    })
    .unwrap_or(false)
}

/// Clears Windows' native Clipboard History (non-pinned items).
pub fn clear_history() -> bool {
    call_on_sta(|| Clipboard::ClearHistory().unwrap_or(false)).unwrap_or(false)
}

/// RAII subscription to Windows' zero-polling `Clipboard::HistoryChanged` and
/// `Clipboard::HistoryEnabledChanged` events on the dedicated STA pump thread.
/// Dropping removes both handlers cleanly.
pub struct HistoryWatch {
    changed_token: Option<i64>,
    enabled_token: Option<i64>,
}

impl HistoryWatch {
    pub fn start(on_change: impl Fn() + Send + Sync + 'static) -> HistoryWatch {
        let cb1 = Arc::new(on_change);
        let cb2 = cb1.clone();
        let (changed_token, enabled_token) = call_on_sta(move || {
            let changed = Clipboard::HistoryChanged(&EventHandler::<ClipboardHistoryChangedEventArgs>::new(move |_, _| {
                cb1();
                Ok(())
            }))
            .ok();
            let enabled = Clipboard::HistoryEnabledChanged(&EventHandler::<IInspectable>::new(move |_, _| {
                cb2();
                Ok(())
            }))
            .ok();
            (changed, enabled)
        })
        .unwrap_or((None, None));
        HistoryWatch { changed_token, enabled_token }
    }
}

impl Drop for HistoryWatch {
    fn drop(&mut self) {
        let changed = self.changed_token.take();
        let enabled = self.enabled_token.take();
        if changed.is_some() || enabled.is_some() {
            post_on_sta(move || {
                if let Some(tok) = changed {
                    let _ = Clipboard::RemoveHistoryChanged(tok);
                }
                if let Some(tok) = enabled {
                    let _ = Clipboard::RemoveHistoryEnabledChanged(tok);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{HistoryWatch, decode_stream_image, unix_ms_from_ticks};
    use rf_core::cliphist::Kept;

    #[test]
    fn ticks_convert_to_unix_ms() {
        assert_eq!(unix_ms_from_ticks(0), 0);
        assert_eq!(unix_ms_from_ticks(116_444_736_000_000_000), 0);
        // 2026-01-01T00:00:00Z = 1_767_225_600_000 ms
        let expected_ms: u64 = 1_767_225_600_000;
        let ticks = 116_444_736_000_000_000 + (expected_ms as i64) * 10_000;
        assert_eq!(unix_ms_from_ticks(ticks), expected_ms);
    }

    #[test]
    fn decode_stream_image_handles_png_bmp_and_raw_dib() {
        let png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
        assert_eq!(
            decode_stream_image(png.clone()),
            Some(Kept::Image { png_or_dib: png, is_png: true })
        );

        let mut bmp = vec![0u8; 54];
        bmp[0] = b'B';
        bmp[1] = b'M';
        bmp[14] = 40;
        assert_eq!(
            decode_stream_image(bmp.clone()),
            Some(Kept::Image { png_or_dib: bmp[14..].to_vec(), is_png: false })
        );

        let mut dib = vec![0u8; 40];
        dib[0] = 40;
        assert_eq!(
            decode_stream_image(dib.clone()),
            Some(Kept::Image { png_or_dib: dib, is_png: false })
        );

        assert_eq!(decode_stream_image(vec![1, 2, 3]), None);
    }

    #[test]
    #[ignore = "reads real Windows Clipboard History count/kinds without printing any content; run by hand"]
    fn live_probe_windows_clipboard_history() {
        let enabled = super::is_enabled();
        let watch = HistoryWatch::start(|| {});
        let watch_ok = watch.changed_token.is_some() && watch.enabled_token.is_some();
        let items = super::read_history(rf_core::cliphist::Limits::default());
        let texts = items.iter().filter(|i| matches!(i.kept, Kept::Text(_))).count();
        let images = items.iter().filter(|i| matches!(i.kept, Kept::Image { .. })).count();
        let bytes: usize = items.iter().map(|i| i.kept.size()).sum();
        drop(watch);
        println!("enabled={enabled} watch_ok={watch_ok} total={} texts={texts} images={images} bytes={bytes}", items.len());
        assert!(enabled, "expected Windows Clipboard History enabled on this host");
        assert!(watch_ok, "expected both WinRT HistoryChanged & HistoryEnabledChanged subscriptions");
    }
}
