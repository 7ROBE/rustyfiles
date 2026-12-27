//! Windows Night Light (Blue Light Reduction): reading and writing the on/off state and color
//! temperature (1200 K – 6500 K) directly in Windows' CloudStore registry blobs, with no UI and
//! zero background polling.
//!
//! Windows 10 (1703+) and Windows 11 store Night Light state and warmth in two `REG_BINARY`
//! `Data` values under `HKCU\Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current`:
//! * `default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate`
//! * `default$windows.data.bluelightreduction.settings\windows.data.bluelightreduction.settings`
//!
//! Both blobs carry a 5-byte LEB128 Unix timestamp at bytes `10..15` followed by `2B 0E <len>` and
//! an inner `43 42 01 00` header. Incrementing the timestamp when writing lets Windows'
//! DisplayEnhancementService pick up the change immediately and smoothly fade the screen warmth.
//! All registry writes run off the UI thread; rapid slider drags are coalesced via `Shared<u32>`.

use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_registry::{CURRENT_USER, Type};

use super::Shared;

const STATE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.bluelightreductionstate\windows.data.bluelightreduction.bluelightreductionstate";
const SETTINGS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\CloudStore\Store\DefaultAccount\Current\default$windows.data.bluelightreduction.settings\windows.data.bluelightreduction.settings";

/// Warmest Night Light color temperature Windows accepts (100% strength).
pub const MIN_KELVIN: u32 = 1200;
/// Neutral daylight color temperature Windows accepts (0% strength).
pub const MAX_KELVIN: u32 = 6500;
/// Windows' default Night Light color temperature when no `CF 28` field is present yet.
pub const DEFAULT_KELVIN: u32 = 4800;

/// Snapshot of Windows Night Light state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightLightState {
    /// True when Windows' CloudStore Night Light state blob exists and could be parsed.
    pub available: bool,
    /// True when Night Light tint is currently active.
    pub enabled: bool,
    /// Configured color temperature in Kelvin (`1200..=6500`).
    pub kelvin: u32,
}

impl Default for NightLightState {
    fn default() -> Self {
        Self { available: false, enabled: false, kelvin: DEFAULT_KELVIN }
    }
}

// ------------------------------------------------------------------ pure binary codec

/// Encodes a Kelvin value (`1200..=6500`) into the two bytes Windows stores after `0xCF, 0x28`.
pub fn encode_kelvin(kelvin: u32) -> [u8; 2] {
    let k = kelvin.clamp(MIN_KELVIN, MAX_KELVIN);
    let lo = (((k & 0x3F) << 1) as u8) | 0x80;
    let hi = (k >> 6) as u8;
    [lo, hi]
}

/// Decodes the two bytes following `0xCF, 0x28` back into Kelvin (`1200..=6500`).
pub fn decode_kelvin(lo: u8, hi: u8) -> u32 {
    let k = (((lo & 0x7F) >> 1) as u32) | ((hi as u32) << 6);
    k.clamp(MIN_KELVIN, MAX_KELVIN)
}

/// Maps a Kelvin temperature (`6500 K` cool -> `1200 K` warm) to a `0.0..=1.0` warmth slider fraction
/// (matching Windows Settings' Strength slider: 0% = 6500 K, 100% = 1200 K).
pub fn kelvin_to_strength(kelvin: u32) -> f32 {
    let k = kelvin.clamp(MIN_KELVIN, MAX_KELVIN);
    ((MAX_KELVIN - k) as f32 / (MAX_KELVIN - MIN_KELVIN) as f32).clamp(0.0, 1.0)
}

/// Maps a `0.0..=1.0` warmth slider fraction back to Kelvin (`1200..=6500`).
pub fn strength_to_kelvin(strength: f32) -> u32 {
    let s = strength.clamp(0.0, 1.0);
    let k = (MAX_KELVIN as f32 - s * (MAX_KELVIN - MIN_KELVIN) as f32).round() as u32;
    k.clamp(MIN_KELVIN, MAX_KELVIN)
}

/// Locates `2B 0E <len> 43 42 01 00` and returns the index of `<len>` (normally 18).
fn find_inner_len(data: &[u8]) -> Option<usize> {
    if data.len() < 23 {
        return None;
    }
    for i in 12..data.len().saturating_sub(6) {
        if data[i] == 0x2B
            && data[i + 1] == 0x0E
            && data.get(i + 3..i + 7) == Some(&[0x43, 0x42, 0x01, 0x00])
        {
            return Some(i + 2);
        }
    }
    None
}

/// Increments the LEB128 Unix timestamp in the CloudStore outer header (`data[10..ts_end]`) in place
/// so Windows treats the written blob as newer than its cached version.
fn bump_timestamp(data: &mut [u8], len_idx: usize, now_secs: u64) {
    // Standard outer layout: `43 42 01 00 0A 02 01 00 2A 06 <5-byte LEB128> 2A 2B 0E <len>`
    // (`len_idx` is 18, timestamp occupies `10..15`).
    if len_idx < 14 || data.get(8) != Some(&0x2A) {
        return;
    }
    let ts_start = 10usize;
    let mut ts_end = ts_start;
    let mut cur = 0u64;
    let mut shift = 0u32;
    while ts_end < len_idx.saturating_sub(2) && shift < 63 {
        let b = data[ts_end];
        cur |= u64::from(b & 0x7F) << shift;
        ts_end += 1;
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    let width = ts_end.saturating_sub(ts_start);
    if width == 0 || width > 9 {
        return;
    }
    let max_fit = (1u64 << (width * 7)) - 1;
    let next = cur.max(now_secs).saturating_add(1).min(max_fit);
    for idx in 0..width {
        let mut byte = ((next >> (idx * 7)) & 0x7F) as u8;
        if idx + 1 < width {
            byte |= 0x80;
        }
        data[ts_start + idx] = byte;
    }
}

/// Parses whether Night Light is enabled from a `bluelightreductionstate` `Data` blob.
pub fn is_enabled_bytes(data: &[u8]) -> Option<bool> {
    let len_idx = find_inner_len(data)?;
    let flag_idx = len_idx + 5;
    Some(data.get(flag_idx..flag_idx + 2) == Some(&[0x10, 0x00]))
}

/// Returns an updated `bluelightreductionstate` `Data` blob with Night Light toggled to `enabled`.
pub fn set_enabled_bytes(data: &[u8], enabled: bool, now_secs: u64) -> Option<Vec<u8>> {
    let len_idx = find_inner_len(data)?;
    let flag_idx = len_idx + 5;
    if flag_idx > data.len() {
        return None;
    }
    let was_on = data.get(flag_idx..flag_idx + 2) == Some(&[0x10, 0x00]);
    let mut out = data.to_vec();
    if enabled && !was_on {
        out[len_idx] = out[len_idx].checked_add(2)?;
        out.splice(flag_idx..flag_idx, [0x10, 0x00]);
    } else if !enabled && was_on {
        out[len_idx] = out[len_idx].checked_sub(2)?;
        out.drain(flag_idx..flag_idx + 2);
    }
    bump_timestamp(&mut out, len_idx, now_secs);
    Some(out)
}

/// Parses the Night Light color temperature in Kelvin from a `bluelightreduction.settings` `Data` blob.
/// Returns [`DEFAULT_KELVIN`] when the blob is valid but has no explicit `CF 28` override yet.
pub fn kelvin_from_bytes(data: &[u8]) -> Option<u32> {
    let len_idx = find_inner_len(data)?;
    let payload_start = len_idx + 1;
    let payload_len = usize::from(data[len_idx]);
    let payload_end = (payload_start + payload_len).min(data.len());
    let scan_start = (payload_start + 4).min(payload_end);
    for i in scan_start..payload_end.saturating_sub(3) {
        if data[i] == 0xCF && data[i + 1] == 0x28 {
            return Some(decode_kelvin(data[i + 2], data[i + 3]));
        }
    }
    Some(DEFAULT_KELVIN)
}

/// Returns an updated `bluelightreduction.settings` `Data` blob carrying `kelvin`.
pub fn set_kelvin_bytes(data: &[u8], kelvin: u32, now_secs: u64) -> Option<Vec<u8>> {
    let len_idx = find_inner_len(data)?;
    let payload_start = len_idx + 1;
    let payload_len = usize::from(data[len_idx]);
    let payload_end = (payload_start + payload_len).min(data.len());
    let scan_start = (payload_start + 4).min(payload_end);
    let [lo, hi] = encode_kelvin(kelvin);
    let mut out = data.to_vec();

    // Update in place if `CF 28` already exists inside the inner payload.
    for i in scan_start..payload_end.saturating_sub(3) {
        if out[i] == 0xCF && out[i + 1] == 0x28 {
            out[i + 2] = lo;
            out[i + 3] = hi;
            bump_timestamp(&mut out, len_idx, now_secs);
            return Some(out);
        }
    }

    // Fresh Windows defaults omit `CF 28`: insert it in ascending field order before `CA 32`,
    // `CA 3C`, or the inner struct's trailing `00` terminator.
    let mut insert_at = payload_end.saturating_sub(1).max(scan_start);
    for marker in [[0xCAu8, 0x32], [0xCA, 0x3C]] {
        if let Some(rel) = out[scan_start..payload_end].windows(2).position(|w| w == marker) {
            insert_at = scan_start + rel;
            break;
        }
    }
    out[len_idx] = out[len_idx].checked_add(4)?;
    out.splice(insert_at..insert_at, [0xCF, 0x28, lo, hi]);
    bump_timestamp(&mut out, len_idx, now_secs);
    Some(out)
}

// ------------------------------------------------------------------ live Windows registry access

fn now_unix_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn read_blob(subkey: &str) -> Option<Vec<u8>> {
    let key = CURRENT_USER.open(subkey).ok()?;
    let val = key.get_value("Data").ok()?;
    Some(val.to_vec())
}

fn write_blob(subkey: &str, bytes: &[u8]) -> bool {
    let Ok(key) = CURRENT_USER.create(subkey) else {
        log::warn!("nightlight: could not open registry key");
        return false;
    };
    if let Err(e) = key.set_bytes("Data", Type::Bytes, bytes) {
        log::warn!("nightlight: failed to write Data blob: {e}");
        return false;
    }
    true
}

/// Reads the current Night Light on/off state and color temperature (blocking; call off UI thread).
pub fn read() -> NightLightState {
    let Some(state_blob) = read_blob(STATE_KEY) else {
        return NightLightState::default();
    };
    let Some(enabled) = is_enabled_bytes(&state_blob) else {
        return NightLightState::default();
    };
    let kelvin = read_blob(SETTINGS_KEY)
        .and_then(|b| kelvin_from_bytes(&b))
        .unwrap_or(DEFAULT_KELVIN);
    NightLightState { available: true, enabled, kelvin }
}

/// Toggles Windows Night Light on or off (blocking; call off UI thread). Returns true when written.
pub fn set_enabled(enabled: bool) -> bool {
    let Some(blob) = read_blob(STATE_KEY) else { return false };
    let Some(updated) = set_enabled_bytes(&blob, enabled, now_unix_secs()) else { return false };
    write_blob(STATE_KEY, &updated)
}

/// Writes the Night Light color temperature in Kelvin (blocking; call off UI thread).
pub fn set_kelvin(kelvin: u32) -> bool {
    let Some(blob) = read_blob(SETTINGS_KEY) else { return false };
    let Some(updated) = set_kelvin_bytes(&blob, kelvin, now_unix_secs()) else { return false };
    write_blob(SETTINGS_KEY, &updated)
}

/// Coalesces rapid warmth-slider drags so only the newest Kelvin value is written off the UI thread.
pub fn set_kelvin_async(kelvin: u32) {
    static PENDING: OnceLock<Arc<Shared<u32>>> = OnceLock::new();
    let q = PENDING.get_or_init(Shared::new);
    if q.push(kelvin) {
        let worker_q = q.clone();
        let spawned = std::thread::Builder::new().name("rf-nightlight".into()).spawn(move || {
            while let Some(k) = worker_q.take() {
                let _ = set_kelvin(k);
            }
        });
        if let Err(e) = spawned {
            log::warn!("nightlight: worker thread did not start: {e}");
            let _ = q.take();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exact 27-byte `bluelightreductionstate` blob read from Windows 11 26H2 (build 26300), OFF.
    const WIN11_STATE_OFF: [u8; 27] = [
        0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06, 0xA5, 0xEF, 0x99, 0xD9, 0x06,
        0x2A, 0x2B, 0x0E, 0x05, 0x43, 0x42, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    /// Exact 43-byte `bluelightreduction.settings` blob read from Windows 11 26H2 (build 26300), default (no CF 28 yet).
    const WIN11_SETTINGS_DEFAULT: [u8; 43] = [
        0x43, 0x42, 0x01, 0x00, 0x0A, 0x02, 0x01, 0x00, 0x2A, 0x06, 0x9F, 0x85, 0xF3, 0xCC, 0x06,
        0x2A, 0x2B, 0x0E, 0x15, 0x43, 0x42, 0x01, 0x00, 0xCA, 0x14, 0x0E, 0x15, 0x00, 0xCA, 0x1E,
        0x0E, 0x07, 0x00, 0xCA, 0x32, 0x00, 0xCA, 0x3C, 0x00, 0x00, 0x00, 0x00, 0x00,
    ];

    #[test]
    fn kelvin_encoding_roundtrips_across_windows_range() {
        for k in [1200u32, 1900, 2700, 3400, 4800, 5600, 6500] {
            let [lo, hi] = encode_kelvin(k);
            assert_eq!(lo & 0x80, 0x80, "continuation bit set for {k}K");
            assert_eq!(lo & 0x01, 0x00, "LSB clear for {k}K");
            assert_eq!(decode_kelvin(lo, hi), k, "roundtrip failed for {k}K");
        }
        assert_eq!(encode_kelvin(4800), [0x80, 0x4B]);
        assert_eq!(encode_kelvin(1200), [0xE0, 0x12]);
        assert_eq!(encode_kelvin(6500), [0xC8, 0x65]);
        assert_eq!(decode_kelvin(0x80, 0x4B), 4800);
    }

    #[test]
    fn strength_slider_maps_cool_to_zero_and_warmest_to_one() {
        assert_eq!(kelvin_to_strength(MAX_KELVIN), 0.0);
        assert_eq!(kelvin_to_strength(MIN_KELVIN), 1.0);
        assert_eq!(strength_to_kelvin(0.0), MAX_KELVIN);
        assert_eq!(strength_to_kelvin(1.0), MIN_KELVIN);
        let mid = strength_to_kelvin(0.5);
        assert_eq!(mid, 3850);
        assert!((kelvin_to_strength(mid) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn state_blob_toggles_off_to_on_and_back_with_monotonic_timestamp() {
        assert_eq!(is_enabled_bytes(&WIN11_STATE_OFF), Some(false));

        let on = set_enabled_bytes(&WIN11_STATE_OFF, true, 1_800_000_000).unwrap();
        assert_eq!(on.len(), WIN11_STATE_OFF.len() + 2);
        assert_eq!(on[18], 0x07, "inner length grew by 2");
        assert_eq!(&on[23..25], &[0x10, 0x00]);
        assert_eq!(is_enabled_bytes(&on), Some(true));
        assert_ne!(&on[10..15], &WIN11_STATE_OFF[10..15], "timestamp advanced");

        // Enabling when already enabled stays idempotent in length and flag while bumping timestamp.
        let on2 = set_enabled_bytes(&on, true, 1_800_000_000).unwrap();
        assert_eq!(on2.len(), on.len());
        assert_eq!(is_enabled_bytes(&on2), Some(true));
        assert_ne!(&on2[10..15], &on[10..15]);

        // Disabling restores the exact 27-byte structure and length byte.
        let off = set_enabled_bytes(&on2, false, 1_800_000_000).unwrap();
        assert_eq!(off.len(), WIN11_STATE_OFF.len());
        assert_eq!(off[18], 0x05);
        assert_eq!(is_enabled_bytes(&off), Some(false));
        assert_eq!(&off[19..], &WIN11_STATE_OFF[19..]);
    }

    #[test]
    fn settings_blob_inserts_and_updates_kelvin_cleanly() {
        assert_eq!(kelvin_from_bytes(&WIN11_SETTINGS_DEFAULT), Some(DEFAULT_KELVIN));

        // First write inserts `CF 28 <lo> <hi>` right before `CA 32` and grows length by 4.
        let warm = set_kelvin_bytes(&WIN11_SETTINGS_DEFAULT, 2700, 1_800_000_000).unwrap();
        assert_eq!(warm.len(), WIN11_SETTINGS_DEFAULT.len() + 4);
        assert_eq!(warm[18], 0x15 + 4);
        assert_eq!(kelvin_from_bytes(&warm), Some(2700));
        let pos = warm.windows(2).position(|w| w == [0xCF, 0x28]).unwrap();
        assert_eq!(&warm[pos + 4..pos + 6], &[0xCA, 0x32], "inserted before CA 32");

        // Second write overwrites `CF 28` bytes in place without growing the blob again.
        let cooler = set_kelvin_bytes(&warm, 5200, 1_800_000_000).unwrap();
        assert_eq!(cooler.len(), warm.len());
        assert_eq!(cooler[18], warm[18]);
        assert_eq!(kelvin_from_bytes(&cooler), Some(5200));
        assert_ne!(&cooler[10..15], &warm[10..15], "timestamp advanced");
    }

    #[test]
    fn short_or_invalid_blobs_are_rejected_safely() {
        assert_eq!(is_enabled_bytes(&[]), None);
        assert_eq!(is_enabled_bytes(&[0u8; 20]), None);
        assert_eq!(set_enabled_bytes(&[0u8; 20], true, 100), None);
        assert_eq!(kelvin_from_bytes(&[0u8; 20]), None);
        assert_eq!(set_kelvin_bytes(&[0u8; 20], 3000, 100), None);
    }

    /// Manual live verification on a real Windows desktop: toggles Night Light on for 1 s and
    /// restores the exact previous state/temperature.
    #[test]
    #[ignore = "temporarily toggles Windows Night Light on the live desktop; run by hand"]
    fn live_night_light_roundtrip() {
        let before = read();
        println!("before: {before:?}");
        assert!(before.available);
        assert!(set_enabled(!before.enabled));
        let flipped = read();
        println!("flipped: {flipped:?}");
        assert_eq!(flipped.enabled, !before.enabled);
        assert!(set_enabled(before.enabled));
        let after = read();
        println!("after: {after:?}");
        assert_eq!(after.enabled, before.enabled);
    }
}
