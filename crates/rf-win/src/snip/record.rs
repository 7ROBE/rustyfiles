//! Pure-Rust Windows Media Foundation H.264 MP4 Screen Recorder (`rf-win`).
//!
//! Zero external tools (no ffmpeg), zero new Cargo dependencies:
//! - Captures any screen region at 30 FPS via fast GDI `BitBlt` into a bottom-up 32-bit DIB
//!   (`MFVideoFormat_RGB32`), feeding Windows' built-in Media Foundation H.264 `IMFSinkWriter`
//!   (`MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS = 1`) on a dedicated background thread.
//! - Supports Pause / Resume, Stop & Finalize, live elapsed recording time, and automatic saving
//!   into `Videos\Captures` (falling back to `Pictures\Screenshots`).

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use rf_core::desktop::geom::Rect;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HGDIOBJ, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{HSTRING, Interface, PCWSTR};

const FPS: u32 = 30;
const FRAME_DURATION_100NS: i64 = 10_000_000 / (FPS as i64);

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn ensure_mf() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

type CreateWriterFn = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut c_void, *mut *mut c_void) -> windows::core::HRESULT;

fn create_sink_writer(path: &Path, attrs: &IMFAttributes) -> Result<IMFSinkWriter> {
    use windows::Win32::System::LibraryLoader::GetProcAddress;
    use windows::core::{PCSTR, w};
    static LIB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let lib = *LIB.get_or_init(|| unsafe { crate::load_system_dll(w!("mfreadwrite.dll")).map_or(0, |h| h.0 as usize) });
    ensure!(lib != 0, "mfreadwrite.dll is not available");
    let proc = unsafe {
        GetProcAddress(
            windows::Win32::Foundation::HMODULE(lib as *mut c_void),
            PCSTR(b"MFCreateSinkWriterFromURL\0".as_ptr()),
        )
    }
    .ok_or_else(|| anyhow!("MFCreateSinkWriterFromURL not found"))?;
    let f: CreateWriterFn = unsafe { std::mem::transmute(proc) };
    let url = HSTRING::from(path.as_os_str());
    let mut out: *mut c_void = std::ptr::null_mut();
    unsafe { f(PCWSTR(url.as_ptr()), std::ptr::null_mut(), attrs.as_raw(), &mut out).ok()? };
    ensure!(!out.is_null(), "MFCreateSinkWriterFromURL returned null");
    Ok(unsafe { IMFSinkWriter::from_raw(out) })
}

/// Ensures H.264-compatible even dimensions clamped to `[64, 7680]`. Pure.
pub fn even_record_dims(w: i32, h: i32) -> (u32, u32) {
    let ew = ((w.clamp(64, 7680)) as u32) & !1;
    let eh = ((h.clamp(64, 4320)) as u32) & !1;
    (ew.max(64), eh.max(64))
}

/// Target folder for saved screen recordings (`Videos\Captures`, falling back to `Pictures\Screenshots`).
pub fn recordings_dir() -> Option<PathBuf> {
    if let Some(videos) = crate::known::KnownFolder::Videos.path() {
        let cap = videos.join("Captures");
        if std::fs::create_dir_all(&cap).is_ok() {
            return Some(cap);
        }
        return Some(videos);
    }
    super::save::screenshots_dir()
}

/// Generates a non-colliding `.mp4` path inside `dir`.
pub fn next_recording_path(dir: &Path, stem: &str) -> PathBuf {
    let now = super::save::local_time();
    let base = format!(
        "{stem} {:04}-{:02}-{:02} {:02}{:02}{:02}",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    );
    let first = dir.join(format!("{base}.mp4"));
    if !first.exists() {
        return first;
    }
    for n in 2..=999 {
        let p = dir.join(format!("{base} ({n}).mp4"));
        if !p.exists() {
            return p;
        }
    }
    first
}

/// Handle to a live background screen recording session.
pub struct ScreenRecorder {
    stop_flag: Arc<AtomicBool>,
    paused_flag: Arc<AtomicBool>,
    elapsed_ms: Arc<AtomicU64>,
    output_path: PathBuf,
    thread: Option<JoinHandle<Result<PathBuf>>>,
}

impl ScreenRecorder {
    /// Starts recording `region` (virtual-screen pixels) to `output_path` at 30 FPS H.264 MP4.
    pub fn start(region: Rect, output_path: PathBuf) -> Result<Self> {
        let (w, h) = even_record_dims(region.width(), region.height());
        let stop_flag = Arc::new(AtomicBool::new(false));
        let paused_flag = Arc::new(AtomicBool::new(false));
        let elapsed_ms = Arc::new(AtomicU64::new(0));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();

        let sf = stop_flag.clone();
        let pf = paused_flag.clone();
        let em = elapsed_ms.clone();
        let path = output_path.clone();
        let origin_x = region.left;
        let origin_y = region.top;

        let handle = std::thread::Builder::new()
            .name("rf-snip-record".into())
            .spawn(move || record_loop(origin_x, origin_y, w, h, path, sf, pf, em, ready_tx))
            .context("could not spawn screen recorder thread")?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                paused_flag,
                elapsed_ms,
                output_path,
                thread: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = handle.join();
                Err(anyhow!("screen recorder timed out while initializing"))
            }
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_flag.load(Ordering::Relaxed)
    }

    pub fn toggle_pause(&self) -> bool {
        let prev = self.paused_flag.load(Ordering::Relaxed);
        self.paused_flag.store(!prev, Ordering::Relaxed);
        !prev
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed_ms.load(Ordering::Relaxed)
    }

    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Signals stop, waits for MP4 finalization on the worker thread, and returns the saved path.
    pub fn stop(mut self) -> Result<PathBuf> {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            h.join().map_err(|_| anyhow!("screen recorder thread panicked"))?
        } else {
            Ok(self.output_path.clone())
        }
    }
}

impl Drop for ScreenRecorder {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn record_loop(
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
    path: PathBuf,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    elapsed_ms: Arc<AtomicU64>,
    ready_tx: std::sync::mpsc::Sender<Result<()>>,
) -> Result<PathBuf> {
    ensure_mf();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let init = (|| -> Result<(IMFSinkWriter, u32)> {
        let mut attrs: Option<IMFAttributes> = None;
        unsafe { MFCreateAttributes(&mut attrs, 4)? };
        let attrs = attrs.ok_or_else(|| anyhow!("MFCreateAttributes failed"))?;
        unsafe {
            let _ = attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1);
            let _ = attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1);
            let _ = attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4);
        }
        let writer = create_sink_writer(&path, &attrs)?;

        let out_type = unsafe { MFCreateMediaType()? };
        let bitrate = ((width as u64 * height as u64 * 4).clamp(2_500_000, 14_000_000)) as u32;
        unsafe {
            out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            out_type.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
            out_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, 100); // High profile
        }
        let stream_idx = unsafe { writer.AddStream(&out_type)? };

        let in_type = unsafe { MFCreateMediaType()? };
        unsafe {
            in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            in_type.SetUINT64(&MF_MT_FRAME_RATE, pack(FPS, 1))?;
            in_type.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            writer.SetInputMediaType(stream_idx, &in_type, None)?;
            writer.BeginWriting()?;
        }
        Ok((writer, stream_idx))
    })();

    let (writer, stream_idx) = match init {
        Ok(pair) => {
            let _ = ready_tx.send(Ok(()));
            pair
        }
        Err(e) => {
            let _ = std::fs::remove_file(&path);
            let _ = ready_tx.send(Err(anyhow!("H.264 recorder init failed: {e:#}")));
            return Err(e);
        }
    };

    // Prepare reusable bottom-up 32-bit DIB for fast zero-alloc BitBlt capture (matches RGB32!)
    let byte_len = (width as usize) * (height as usize) * 4;
    let frame_period = Duration::from_nanos(1_000_000_000 / (FPS as u64));
    let mut sample_time_100ns: i64 = 0;

    unsafe {
        let screen_dc = GetDC(None);
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: height as i32, // Positive = bottom-up, exact MFVideoFormat_RGB32 layout
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        if let Ok(bmp) = dib {
            let old = SelectObject(mem_dc, HGDIOBJ(bmp.0));
            let mut next_tick = Instant::now();

            while !stop.load(Ordering::Acquire) {
                if paused.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(30));
                    next_tick = Instant::now();
                    continue;
                }
                if !bits.is_null()
                    && BitBlt(mem_dc, 0, 0, width as i32, height as i32, Some(screen_dc), origin_x, origin_y, SRCCOPY).is_ok()
                {
                    if let Ok(buf) = MFCreateMemoryBuffer(byte_len as u32) {
                        let mut dst_ptr = std::ptr::null_mut();
                        if buf.Lock(&mut dst_ptr, None, None).is_ok() {
                            std::ptr::copy_nonoverlapping(bits as *const u8, dst_ptr, byte_len);
                            let _ = buf.Unlock();
                            let _ = buf.SetCurrentLength(byte_len as u32);
                            if let Ok(sample) = MFCreateSample() {
                                let _ = sample.AddBuffer(&buf);
                                let _ = sample.SetSampleTime(sample_time_100ns);
                                let _ = sample.SetSampleDuration(FRAME_DURATION_100NS);
                                if writer.WriteSample(stream_idx, &sample).is_ok() {
                                    sample_time_100ns += FRAME_DURATION_100NS;
                                    elapsed_ms.store((sample_time_100ns / 10_000) as u64, Ordering::Relaxed);
                                }
                            }
                        }
                    }
                }
                next_tick += frame_period;
                let now = Instant::now();
                if next_tick > now {
                    std::thread::sleep(next_tick - now);
                } else {
                    next_tick = now;
                }
            }

            SelectObject(mem_dc, old);
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
        let _ = writer.Finalize();
    }

    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_dims_are_always_even_for_h264() {
        assert_eq!(even_record_dims(1919, 1079), (1918, 1078));
        assert_eq!(even_record_dims(1920, 1080), (1920, 1080));
        assert_eq!(even_record_dims(10, 15), (64, 64));
    }
}
