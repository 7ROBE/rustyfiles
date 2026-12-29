//! Shared weather state for the Dock pill (on either Left or Right island) and the rich
//! HyperGlass Weather flyout (`weather_view.rs`).
//!
//! Fetches full 10-day + hourly Open-Meteo forecasts off the UI thread for the current/primary
//! city and any user-saved cities, keeping `Observation` synchronized so both islands and the
//! flyout share one cache and make zero duplicate network requests.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::*;
use rf_win::weather::{self, FullForecast, GeoPlace, Observation};
use rf_win::weather_location;

use crate::settings::{SavedWeatherCity, Settings};

/// Key used in `WeatherStore::forecasts` for the primary / current-position location.
pub const PRIMARY_KEY: &str = "";

#[derive(Clone, Debug, Default)]
pub struct WeatherStore {
    /// Cached full forecasts keyed by `PRIMARY_KEY` (current position or `dock_weather_city`)
    /// or by `SavedWeatherCity::name`.
    pub forecasts: HashMap<String, FullForecast>,
    /// Display name resolved for the primary location (e.g., `"Riyadh"` or `"Current position"`).
    pub primary_name: String,
    /// True when the primary location came from Windows Location service rather than a typed city.
    pub primary_is_location: bool,
    /// Last resolved primary coordinates (reusable by Prayer Times if sharing auto-location).
    pub primary_coords: Option<(f64, f64)>,
    pub loading: bool,
    pub last_error: Option<String>,
    pub generation: u64,
    pub last_good_at: Option<Instant>,
}

impl Global for WeatherStore {}

fn ensure(cx: &mut App) -> &mut WeatherStore {
    if !cx.has_global::<WeatherStore>() {
        cx.set_global(WeatherStore::default());
    }
    cx.global_mut::<WeatherStore>()
}

/// The active city key (`PRIMARY_KEY` or a saved city's name).
pub fn active_key(cx: &App) -> String {
    let Some(s) = cx.try_global::<Settings>() else {
        return PRIMARY_KEY.to_string();
    };
    let active = s.weather_active_city.trim();
    if !active.is_empty() && s.weather_saved_cities.iter().any(|c| c.name.eq_ignore_ascii_case(active)) {
        active.to_string()
    } else {
        PRIMARY_KEY.to_string()
    }
}

/// Active forecast for the selected city (falling back to primary if needed).
pub fn active_forecast(cx: &App) -> Option<FullForecast> {
    let store = cx.try_global::<WeatherStore>()?;
    let key = active_key(cx);
    store
        .forecasts
        .get(&key)
        .or_else(|| store.forecasts.get(PRIMARY_KEY))
        .cloned()
}

/// Forecast for a specific city key (`PRIMARY_KEY` or saved city name).
pub fn forecast_for(key: &str, cx: &App) -> Option<FullForecast> {
    cx.try_global::<WeatherStore>()?.forecasts.get(key).cloned()
}

/// Current weather observation shown on the Dock pill.
pub fn observation(cx: &App) -> Option<Observation> {
    active_forecast(cx).map(|f| f.observation)
}

/// Display name for the active weather city (e.g. `"Toronto"` / `"Riyadh"` / `"Current position"`).
pub fn active_city_label(cx: &App) -> String {
    let key = active_key(cx);
    if !key.is_empty() {
        return key;
    }
    if let Some(store) = cx.try_global::<WeatherStore>() {
        if !store.primary_name.trim().is_empty() {
            return store.primary_name.clone();
        }
    }
    if let Some(s) = cx.try_global::<Settings>() {
        let c = s.dock_weather_city.trim();
        if !c.is_empty() {
            return c.to_string();
        }
        if s.dock_weather_location {
            return crate::t!("Mevcut konum").to_string();
        }
    }
    String::new()
}

/// Whether the active weather selection represents the current GPS/Windows position.
pub fn active_is_current_position(cx: &App) -> bool {
    active_key(cx).is_empty() && cx.try_global::<WeatherStore>().is_some_and(|st| st.primary_is_location)
}

/// Last resolved primary coordinates (if any), for sharing with Prayer Times.
pub fn primary_coords(cx: &App) -> Option<(f64, f64)> {
    cx.try_global::<WeatherStore>().and_then(|st| st.primary_coords)
}

/// Whether weather has any configured source (typed city, Windows location, or saved cities).
pub fn has_source(s: &Settings) -> bool {
    !s.dock_weather_city.trim().is_empty() || s.dock_weather_location || !s.weather_saved_cities.is_empty()
}

/// Notifies Dock islands and panels so Dock weather pill width/look and open flyout update immediately.
fn notify_weather_views(cx: &mut App) {
    super::host::sync_left_widgets(cx);
    cx.refresh_windows();
}

/// Starts (or restarts) the background weather refresh poller for the Dock process.
pub fn start_or_reload(cx: &mut App) {
    let (city, use_location, saved) = match cx.try_global::<Settings>() {
        Some(s) => (s.dock_weather_city.trim().to_string(), s.dock_weather_location, s.weather_saved_cities.clone()),
        None => return,
    };
    let seq = {
        let st = ensure(cx);
        st.generation = st.generation.wrapping_add(1);
        st.loading = !city.is_empty() || use_location || !saved.is_empty();
        st.last_error = None;
        if city.is_empty() && !use_location && saved.is_empty() {
            st.forecasts.clear();
            st.primary_name.clear();
            st.primary_coords = None;
        }
        st.generation
    };
    notify_weather_views(cx);
    if city.is_empty() && !use_location && saved.is_empty() {
        return;
    }

    cx.spawn(async move |cx| {
        let mut failures = 0u32;
        loop {
            let alive = cx
                .update(|cx| cx.try_global::<WeatherStore>().is_some_and(|st| st.generation == seq));
            if !alive {
                break;
            }
            let (city_now, loc_now, saved_now) = cx.update(|cx| {
                cx.try_global::<Settings>()
                    .map(|s| (s.dock_weather_city.trim().to_string(), s.dock_weather_location, s.weather_saved_cities.clone()))
                    .unwrap_or_default()
            });
            let result = cx
                .background_executor()
                .spawn(async move { fetch_all(&city_now, loc_now, &saved_now) })
                .await;

            let mut any_ok = false;
            let still_alive = cx.update(|cx| {
                let st = ensure(cx);
                if st.generation != seq {
                    return false;
                }
                st.loading = false;
                if let Some((name, is_loc, coords, fc)) = result.primary {
                    st.primary_name = name;
                    st.primary_is_location = is_loc;
                    st.primary_coords = Some(coords);
                    st.forecasts.insert(PRIMARY_KEY.to_string(), fc);
                    st.last_good_at = Some(Instant::now());
                    st.last_error = None;
                    any_ok = true;
                } else if let Some(err) = result.primary_err {
                    st.last_error = Some(err);
                }
                for (name, fc) in result.saved {
                    st.forecasts.insert(name, fc);
                    any_ok = true;
                }
                notify_weather_views(cx);
                true
            });
            if !still_alive {
                break;
            }
            let wait = if any_ok {
                failures = 0;
                weather::REFRESH_EVERY
            } else {
                failures = failures.saturating_add(1);
                Duration::from_secs(5 * 60).saturating_mul(1u32 << failures.saturating_sub(1).min(3)).min(weather::REFRESH_EVERY)
            };
            cx.background_executor().timer(wait).await;
        }
    })
    .detach();
}

/// Forces an immediate background refresh of all configured weather locations.
pub fn refresh_now(cx: &mut App) {
    start_or_reload(cx);
}

/// Selects a city (`PRIMARY_KEY` for current position/primary, or saved city name) and persists it.
pub fn select_city(key: String, cx: &mut App) {
    let normalized = key.trim().to_string();
    crate::settings::update(cx, |s| {
        s.weather_active_city = normalized.clone();
    });
    let needs_fetch = cx
        .try_global::<WeatherStore>()
        .is_none_or(|st| !st.forecasts.contains_key(&normalized));
    if needs_fetch {
        refresh_now(cx);
    } else {
        notify_weather_views(cx);
    }
}

/// Adds a searched city to `Settings::weather_saved_cities` (deduplicated) and selects it.
pub fn add_saved_city(place: GeoPlace, select: bool, cx: &mut App) {
    let saved = SavedWeatherCity {
        name: place.name.clone(),
        region: place.admin1.clone(),
        country: place.country.clone(),
        latitude: place.latitude,
        longitude: place.longitude,
    };
    let city_name = saved.name.clone();
    let (lat, lon) = (saved.latitude, saved.longitude);
    crate::settings::update(cx, |s| {
        if !s.weather_saved_cities.iter().any(|c| c.name.eq_ignore_ascii_case(&saved.name) && c.country.eq_ignore_ascii_case(&saved.country)) {
            s.weather_saved_cities.push(saved);
        }
        if select {
            s.weather_active_city = city_name.clone();
        }
    });
    cx.spawn(async move |cx| {
        let fc = cx
            .background_executor()
            .spawn(async move { weather::fetch_full_forecast(lat, lon).ok() })
            .await;
        if let Some(fc) = fc {
            cx.update(|cx| {
                ensure(cx).forecasts.insert(city_name, fc);
                notify_weather_views(cx);
            });
        }
    })
    .detach();
}

/// Removes a saved city by name.
pub fn remove_saved_city(name: &str, cx: &mut App) {
    let target = name.to_string();
    crate::settings::update(cx, |s| {
        s.weather_saved_cities.retain(|c| !c.name.eq_ignore_ascii_case(&target));
        if s.weather_active_city.eq_ignore_ascii_case(&target) {
            s.weather_active_city.clear();
        }
    });
    if let Some(st) = cx.try_global::<WeatherStore>() {
        let mut st = st.clone();
        st.forecasts.remove(&target);
        cx.set_global(st);
    }
    notify_weather_views(cx);
}

/// Moves a saved city up (`delta = -1`) or down (`delta = 1`) in `Settings::weather_saved_cities`.
pub fn move_saved_city(idx: usize, delta: i32, cx: &mut App) {
    crate::settings::update(cx, |s| {
        let len = s.weather_saved_cities.len();
        if idx >= len || len < 2 {
            return;
        }
        let target = (idx as i32 + delta.signum()).clamp(0, (len - 1) as i32) as usize;
        s.weather_saved_cities.swap(idx, target);
    });
    notify_weather_views(cx);
}

struct FetchBatch {
    primary: Option<(String, bool, (f64, f64), FullForecast)>,
    primary_err: Option<String>,
    saved: Vec<(String, FullForecast)>,
}

fn fetch_all(city: &str, use_location: bool, saved: &[SavedWeatherCity]) -> FetchBatch {
    let mut batch = FetchBatch { primary: None, primary_err: None, saved: Vec::new() };

    // 1. Primary location: Windows location (if enabled) -> typed city fallback.
    let mut resolved: Option<(String, bool, f64, f64)> = None;
    if use_location {
        if let Some(pos) = weather_location::locate_current_position() {
            let label = if !city.is_empty() { city.to_string() } else { String::new() };
            resolved = Some((label, true, pos.latitude(), pos.longitude()));
        }
    }
    if resolved.is_none() && !city.is_empty() {
        match weather::geocode_city_full(city, "en") {
            Ok(Some(p)) => resolved = Some((p.name, false, p.latitude, p.longitude)),
            Ok(None) => batch.primary_err = Some(format!("City not found: {city}")),
            Err(e) => batch.primary_err = Some(format!("{e:#}")),
        }
    }
    if let Some((name, is_loc, lat, lon)) = resolved {
        match weather::fetch_full_forecast(lat, lon) {
            Ok(fc) => batch.primary = Some((name, is_loc, (lat, lon), fc)),
            Err(e) => batch.primary_err = Some(format!("{e:#}")),
        }
    }

    // 2. Saved cities (up to 10 to stay polite to Open-Meteo).
    for c in saved.iter().take(10) {
        if let Ok(fc) = weather::fetch_full_forecast(c.latitude, c.longitude) {
            batch.saved.push((c.name.clone(), fc));
        }
    }
    batch
}
