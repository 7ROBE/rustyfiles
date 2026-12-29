//! Shared live state for the always-Arabic Prayer Times & Adhkar (`أوقات الصلاة والأذكار`)
//! Dock pill and HyperGlass flyout (`prayer_view.rs`).
//!
//! Coordinates resolve off the UI thread (from `dock_prayer_city`, falling back to
//! `dock_weather_city`, Windows Location, or Makkah `(21.4225, 39.8262)` so the pill is always
//! ready out of the box). Daily astronomical schedules are computed locally in `rf_core::prayer`.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{Datelike as _, Timelike as _};
use gpui::*;
use rf_core::prayer::{self, DhikrCategory, LiveSchedule, PrayerConfig, PrayerMethod};
use rf_win::weather;
use rf_win::weather_location;

use crate::settings::Settings;

/// Default Makkah coordinates used when neither a city nor Windows Location is available.
const MAKKAH_COORDS: (f64, f64) = (21.4225, 39.8262);
const MAKKAH_LABEL_AR: &str = "مكة المكرمة — السعودية";

#[derive(Clone, Debug)]
pub struct PrayerStore {
    pub place_label_ar: String,
    pub coords: (f64, f64),
    pub live: Option<LiveSchedule>,
    pub adhkar_counts: HashMap<&'static str, u16>,
    pub resolving: bool,
    pub generation: u64,
    pub last_alert_key: String,
}

impl Default for PrayerStore {
    fn default() -> Self {
        Self {
            place_label_ar: MAKKAH_LABEL_AR.to_string(),
            coords: MAKKAH_COORDS,
            live: None,
            adhkar_counts: HashMap::new(),
            resolving: false,
            generation: 0,
            last_alert_key: String::new(),
        }
    }
}

impl Global for PrayerStore {}

fn ensure(cx: &mut App) -> &mut PrayerStore {
    if !cx.has_global::<PrayerStore>() {
        cx.set_global(PrayerStore::default());
    }
    cx.global_mut::<PrayerStore>()
}

/// Computes `LiveSchedule` for the current local clock time and active Settings.
fn compute_now(coords: (f64, f64), s: &Settings) -> LiveSchedule {
    let now = chrono::Local::now();
    let tz_offset_min = now.offset().local_minus_utc() / 60;
    let cfg = PrayerConfig {
        latitude: coords.0,
        longitude: coords.1,
        tz_offset_min,
        method: s.dock_prayer_method,
        hanafi_asr: s.dock_prayer_asr_hanafi,
        hijri_offset: s.dock_prayer_hijri_offset,
        hour_12: s.dock_prayer_12h,
    };
    prayer::compute_live(
        now.year(),
        now.month() as u8,
        now.day() as u8,
        now.hour() as u8,
        now.minute() as u8,
        now.second() as u8,
        cfg,
    )
}

/// Current live Arabic prayer schedule (always computes a fresh fallback even before the async task settles).
pub fn live(cx: &App) -> Option<LiveSchedule> {
    if let Some(st) = cx.try_global::<PrayerStore>() {
        if let Some(ref l) = st.live {
            return Some(l.clone());
        }
        if let Some(s) = cx.try_global::<Settings>() {
            return Some(compute_now(st.coords, s));
        }
    }
    cx.try_global::<Settings>().map(|s| compute_now(MAKKAH_COORDS, s))
}

/// Always-Arabic location label (e.g. `"الرياض — السعودية"` or `"مكة المكرمة — السعودية"`).
pub fn place_label(cx: &App) -> String {
    cx.try_global::<PrayerStore>()
        .map(|st| st.place_label_ar.clone())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| MAKKAH_LABEL_AR.to_string())
}

/// Returns current tasbih count for a dhikr id.
pub fn dhikr_count(id: &'static str, cx: &App) -> u16 {
    cx.try_global::<PrayerStore>()
        .and_then(|st| st.adhkar_counts.get(id).copied())
        .unwrap_or(0)
}

/// Increments a dhikr counter (clamped to `target`), refreshing windows immediately.
pub fn tap_dhikr(id: &'static str, target: u16, cx: &mut App) {
    let st = ensure(cx);
    let cur = st.adhkar_counts.entry(id).or_insert(0);
    if *cur < target {
        *cur += 1;
    }
    cx.refresh_windows();
}

/// Resets all counters inside a dhikr category.
pub fn reset_category(category: DhikrCategory, cx: &mut App) {
    let st = ensure(cx);
    for item in prayer::adhkar_for(category) {
        st.adhkar_counts.remove(item.id);
    }
    cx.refresh_windows();
}

/// Picks the most natural Adhkar category for the current time of day.
pub fn suggested_adhkar_category() -> DhikrCategory {
    let hour = chrono::Local::now().hour();
    match hour {
        4..=11 => DhikrCategory::Morning,
        12..=14 => DhikrCategory::AfterPrayer,
        15..=20 => DhikrCategory::Evening,
        _ => DhikrCategory::Sleep,
    }
}

/// Recomputes today's prayer schedule immediately (e.g. after switching method, Asr madhab, 12h, or Hijri offset).
pub fn recompute_now(cx: &mut App) {
    let Some(s) = cx.try_global::<Settings>().cloned() else { return };
    let coords = ensure(cx).coords;
    let next = compute_now(coords, &s);
    ensure(cx).live = Some(next);
    super::host::sync_left_widgets(cx);
    cx.refresh_windows();
}

/// Starts or reloads location resolution and the lightweight Dock countdown ticker.
pub fn start_or_reload(cx: &mut App) {
    let Some(s) = cx.try_global::<Settings>().cloned() else { return };
    let seq = {
        let st = ensure(cx);
        st.generation = st.generation.wrapping_add(1);
        st.resolving = true;
        st.live = Some(compute_now(st.coords, &s));
        st.generation
    };
    cx.refresh_windows();

    let prayer_city = s.dock_prayer_city.trim().to_string();
    let weather_city = s.dock_weather_city.trim().to_string();
    let use_location = s.dock_weather_location;
    let cached_weather_coords = super::weather_state::primary_coords(cx);

    // 1. Resolve location coordinates & Arabic place label off the UI thread.
    cx.spawn(async move |cx| {
        let resolved = cx
            .background_executor()
            .spawn(async move {
                resolve_prayer_place(&prayer_city, &weather_city, use_location, cached_weather_coords)
            })
            .await;

        let ok = cx.update(|cx| {
            let s_now = cx.try_global::<Settings>().cloned();
            let st = ensure(cx);
            if st.generation != seq {
                return false;
            }
            st.resolving = false;
            if let Some((coords, label_ar)) = resolved {
                st.coords = coords;
                st.place_label_ar = label_ar;
            }
            if let Some(s) = s_now {
                st.live = Some(compute_now(st.coords, &s));
            }
            super::host::sync_left_widgets(cx);
            cx.refresh_windows();
            true
        });
        if !ok {
            return;
        }

        // 2. Keep Dock pill countdown & optional Adhan reminders fresh every 15 seconds.
        loop {
            cx.background_executor().timer(Duration::from_secs(15)).await;
            let alive = cx.update(|cx| {
                let Some(s) = cx.try_global::<Settings>().cloned() else { return false };
                let (is_same_gen, coords) = {
                    let st = ensure(cx);
                    (st.generation == seq, st.coords)
                };
                if !is_same_gen {
                    return false;
                }
                let next = compute_now(coords, &s);
                let prev_hm = ensure(cx).live.as_ref().map(|l| (l.next_kind, l.countdown_hm()));
                let new_hm = (next.next_kind, next.countdown_hm());
                maybe_fire_alert(&next, &s, cx);
                ensure(cx).live = Some(next);
                if prev_hm.as_ref() != Some(&new_hm) {
                    cx.refresh_windows();
                }
                true
            });
            if !alive {
                break;
            }
        }
    })
    .detach();
}

/// Fires a gentle Arabic HyperGlass toast banner 10 minutes before and at exact Adhan time.
fn maybe_fire_alert(live: &LiveSchedule, s: &Settings, cx: &mut App) {
    if !s.dock_prayer_alerts || !live.next_kind.is_obligatory() || !s.dock_prayer_place.is_shown() {
        return;
    }
    let now = chrono::Local::now();
    let date_tag = format!("{}-{:02}-{:02}", now.year(), now.month(), now.day());
    let alert = if live.remaining_secs <= 30 {
        let key = format!("{date_tag}:adhan:{:?}", live.next_kind);
        Some((
            key,
            format!("حان الآن موعد أذان {}", live.next_name_ar),
            format!("{} · {}", live.next_time_text, place_label(cx)),
        ))
    } else if (570..=615).contains(&live.remaining_secs) {
        let key = format!("{date_tag}:pre10:{:?}", live.next_kind);
        Some((
            key,
            format!("اقترب موعد صلاة {}", live.next_name_ar),
            format!("متبقي 10 دقائق · {}", live.next_time_text),
        ))
    } else {
        None
    };

    if let Some((key, title, body)) = alert {
        let st = ensure(cx);
        if st.last_alert_key == key {
            return;
        }
        st.last_alert_key = key;
        log::info!("prayer alert: {title} ({body})");
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(900_000);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::toast_banners::push_tray_balloon(
            super::tray_feed::TrayBalloon {
                seq,
                icon_id: 0x5052_4159,
                owner_hwnd: 0,
                app: "أوقات الصلاة".to_string(),
                title,
                text: body,
                kind: rf_win::tray_wire::notify::BalloonKind::Info,
                no_sound: false,
                respect_quiet_time: true,
                icon_rgba: None,
            },
            cx,
        );
    }
}

/// Resolves coordinates and an always-Arabic city — country display name off the UI thread.
fn resolve_prayer_place(
    prayer_city: &str,
    weather_city: &str,
    use_location: bool,
    cached_weather_coords: Option<(f64, f64)>,
) -> Option<((f64, f64), String)> {
    // 1. Explicit Prayer Times city (searched in Arabic first for native Arabic label!)
    if !prayer_city.is_empty() {
        if let Ok(Some(p)) = weather::geocode_city_full(prayer_city, "ar") {
            return Some(((p.latitude, p.longitude), p.display_dash()));
        }
        if let Ok(Some(p)) = weather::geocode_city_full(prayer_city, "en") {
            return Some(((p.latitude, p.longitude), p.display_dash()));
        }
    }
    // 2. Shared Weather city (geocoded in Arabic so the Prayer flyout always shows Arabic city/country!)
    if !weather_city.is_empty() {
        if let Ok(Some(p)) = weather::geocode_city_full(weather_city, "ar") {
            return Some(((p.latitude, p.longitude), p.display_dash()));
        }
        if let Ok(Some(p)) = weather::geocode_city_full(weather_city, "en") {
            return Some(((p.latitude, p.longitude), p.display_dash()));
        }
    }
    // 3. Cached or live Windows Location coordinates
    if let Some(coords) = cached_weather_coords {
        return Some((coords, "الموقع الحالي".to_string()));
    }
    if use_location {
        if let Some(pos) = weather_location::locate_current_position() {
            return Some(((pos.latitude(), pos.longitude()), "الموقع الحالي".to_string()));
        }
    }
    // 4. Default Makkah fallback so the Arabic Prayer Times widget always works immediately
    Some((MAKKAH_COORDS, MAKKAH_LABEL_AR.to_string()))
}

/// Quick Arabic city presets offered inside the Prayer Times inline Settings tab.
pub const QUICK_CITIES: [(&str, &str); 10] = [
    ("مكة المكرمة", "Makkah"),
    ("المدينة المنورة", "Medina"),
    ("الرياض", "Riyadh"),
    ("جدة", "Jeddah"),
    ("القاهرة", "Cairo"),
    ("إسطنبول", "Istanbul"),
    ("دبي", "Dubai"),
    ("الجزائر", "Algiers"),
    ("الكويت", "Kuwait City"),
    ("الدوحة", "Doha"),
];

/// Cycles or updates the prayer calculation method.
pub fn set_method(method: PrayerMethod, cx: &mut App) {
    crate::settings::update(cx, |s| s.dock_prayer_method = method);
    recompute_now(cx);
}
