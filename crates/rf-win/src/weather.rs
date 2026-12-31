//! The weather for the dock's left island: the current temperature and a weather code from Open-Meteo (https://open-meteo.com, no
//! key), for the city the user typed in Settings.
//!
//! PRIVACY. The only thing that ever leaves the machine is the city name the user typed, in one geocoding request, and the
//! coordinates it gave back, in the forecast requests that follow. No location API is asked here (the optional weather from the PC's
//! position is `weather_location.rs`). NO REQUEST IS MADE while the city is
//! empty (not even a failed one): [`WeatherFeed::refresh`] returns before it touches the network.
//!
//! The HTTP is Windows' own (WinHTTP, through the `windows` crate), with timeouts. Everything here blocks: call it from a worker
//! thread, not the UI thread. Parsing and the weather-code mapping are pure and tested with canned answers.

use std::time::Duration;

use serde::Deserialize;

/// How often the app should ask again.
pub const REFRESH_EVERY: Duration = Duration::from_secs(30 * 60);
/// One request's limit for connecting, sending and receiving, each.
pub const TIMEOUT_MS: u32 = 8_000;
/// An answer bigger than this is not an Open-Meteo answer.
const MAX_BODY: usize = 512 * 1024;

const GEOCODING: &str = "https://geocoding-api.open-meteo.com/v1/search";
const FORECAST: &str = "https://api.open-meteo.com/v1/forecast";

/// A place the geocoder found.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

/// The weather right now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Observation {
    /// Degrees Celsius.
    pub temp_c: f32,
    /// WMO weather code (see [`condition`]).
    pub code: u8,
    pub is_day: bool,
}

impl Observation {
    /// "12°".
    pub fn text(&self) -> String {
        self.text_in(false)
    }

    /// "12°" in Celsius or "54°" in Fahrenheit (issue 3632).
    pub fn text_in(&self, fahrenheit: bool) -> String {
        let t = if fahrenheit { self.temp_c * 9.0 / 5.0 + 32.0 } else { self.temp_c };
        temperature_text(t)
    }

    /// The glyph for the condition, in Segoe Fluent Icons.
    pub fn glyph(&self) -> char {
        glyph(self.code, self.is_day)
    }
}

/// The condition families the WMO codes fall into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    Clear,
    MainlyClear,
    PartlyCloudy,
    Overcast,
    Fog,
    Drizzle,
    Rain,
    FreezingRain,
    RainShowers,
    Snow,
    SnowGrains,
    SnowShowers,
    Thunderstorm,
    ThunderstormHail,
    Unknown,
}

/// WMO weather interpretation codes, as Open-Meteo documents them.
pub fn condition(code: u8) -> Condition {
    match code {
        0 => Condition::Clear,
        1 => Condition::MainlyClear,
        2 => Condition::PartlyCloudy,
        3 => Condition::Overcast,
        45 | 48 => Condition::Fog,
        51 | 53 | 55 => Condition::Drizzle,
        56 | 57 | 66 | 67 => Condition::FreezingRain,
        61 | 63 | 65 => Condition::Rain,
        71 | 73 | 75 => Condition::Snow,
        77 => Condition::SnowGrains,
        80..=82 => Condition::RainShowers,
        85 | 86 => Condition::SnowShowers,
        95 => Condition::Thunderstorm,
        96 | 99 => Condition::ThunderstormHail,
        _ => Condition::Unknown,
    }
}

/// The Segoe Fluent Icons code point for a condition. The font has no weather set of its own, only a sun, a moon, a cloud, a drop,
/// a bolt, a snowflake-like asterisk and a "lines" glyph, so conditions share: sun by day and moon by night for clear skies, the
/// cloud for partly cloudy and overcast (and for an unknown code), the lines for fog, the drop for every kind of rain, the asterisk
/// for every kind of snow, the bolt for thunder.
pub fn glyph(code: u8, is_day: bool) -> char {
    match condition(code) {
        Condition::Clear | Condition::MainlyClear => {
            if is_day {
                '\u{E706}'
            } else {
                '\u{EC46}'
            }
        }
        Condition::PartlyCloudy | Condition::Overcast | Condition::Unknown => '\u{E753}',
        Condition::Fog => '\u{EA37}',
        Condition::Drizzle | Condition::Rain | Condition::FreezingRain | Condition::RainShowers => '\u{EB42}',
        Condition::Snow | Condition::SnowGrains | Condition::SnowShowers => '\u{EA38}',
        Condition::Thunderstorm | Condition::ThunderstormHail => '\u{E945}',
    }
}

/// "12°", "-3°", "0°" (a temperature that rounds to zero has no sign).
pub fn temperature_text(t: f32) -> String {
    if !t.is_finite() {
        return String::new();
    }
    format!("{}°", t.round() as i32)
}

/// Percent-encodes a query value (everything but the unreserved characters, UTF-8 bytes).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The geocoding request for a city name (the best hit only).
pub fn geocode_url(city: &str) -> String {
    format!("{GEOCODING}?name={}&count=1&language=en&format=json", percent_encode(city.trim()))
}

/// The forecast request for a place: only the current values we show.
pub fn forecast_url(latitude: f64, longitude: f64) -> String {
    format!("{FORECAST}?latitude={latitude:.4}&longitude={longitude:.4}&current=temperature_2m,weather_code,is_day&timezone=auto")
}

#[derive(Deserialize)]
struct GeoResponse {
    results: Option<Vec<GeoHit>>,
}

#[derive(Deserialize)]
struct GeoHit {
    name: Option<String>,
    latitude: f64,
    longitude: f64,
}

#[derive(Deserialize)]
struct ForecastResponse {
    current: Option<Current>,
}

#[derive(Deserialize)]
struct Current {
    temperature_2m: Option<f64>,
    weather_code: Option<i64>,
    is_day: Option<i64>,
}

/// The geocoder's answer: the first hit, `None` when the city is unknown (the answer then has no `results`).
pub fn parse_geocode(json: &str) -> anyhow::Result<Option<Place>> {
    let r: GeoResponse = serde_json::from_str(json)?;
    Ok(r.results.and_then(|v| v.into_iter().next()).filter(|h| h.latitude.is_finite() && h.longitude.is_finite() && h.latitude.abs() <= 90.0 && h.longitude.abs() <= 180.0).map(
        |h| Place { name: h.name.unwrap_or_default(), latitude: h.latitude, longitude: h.longitude },
    ))
}

/// The forecast's `current` block.
pub fn parse_current(json: &str) -> anyhow::Result<Observation> {
    let r: ForecastResponse = serde_json::from_str(json)?;
    let c = r.current.ok_or_else(|| anyhow::anyhow!("the answer has no current weather"))?;
    let t = c.temperature_2m.ok_or_else(|| anyhow::anyhow!("the answer has no temperature"))?;
    let code = c.weather_code.ok_or_else(|| anyhow::anyhow!("the answer has no weather code"))?;
    anyhow::ensure!(t.is_finite() && (-100.0..=70.0).contains(&t), "a temperature of {t} degrees is not believable");
    Ok(Observation { temp_c: t as f32, code: u8::try_from(code).unwrap_or(u8::MAX), is_day: c.is_day.unwrap_or(1) != 0 })
}

/// The host and the path with its query of an `https://` URL.
fn split_https(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let slash = rest.find('/')?;
    Some((&rest[..slash], &rest[slash..]))
}

/// The host and the port of `host[:port]`; 443 when none is written. WinHTTP takes them apart and refuses "host:8443" as a name
/// (issue 7618: a calendar on a server of one's own).
fn host_and_port(authority: &str) -> Option<(&str, u16)> {
    match authority.rsplit_once(':') {
        // (the colons of "[::1]" are the address's own)
        Some((host, port)) if !host.contains(':') || host.ends_with(']') => Some((host, if port.is_empty() { 443 } else { port.parse().ok()? })),
        _ => Some((authority, 443)),
    }
}

/// A closed-on-drop WinHTTP handle.
struct Handle(*mut std::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn nonnull(h: *mut std::ffi::c_void, what: &str) -> anyhow::Result<Handle> {
    if h.is_null() {
        anyhow::bail!("{what}: {}", windows::core::Error::from_thread());
    }
    Ok(Handle(h))
}

/// GET of an `https://` URL with WinHTTP; the body as text. Errors for a status other than 200, a body over the limit, a timeout.
pub fn http_get(url: &str, timeout_ms: u32) -> anyhow::Result<String> {
    http_get_limited(url, timeout_ms, MAX_BODY)
}

/// [`http_get`] with a body of at most `max_body` bytes (a published calendar of several years is bigger than a forecast).
pub fn http_get_limited(url: &str, timeout_ms: u32, max_body: usize) -> anyhow::Result<String> {
    use windows::Win32::Networking::WinHttp::{
        WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpConnect,
        WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    };
    use windows::core::{PCWSTR, w};
    let (host, path) = split_https(url).and_then(|(authority, path)| Some((host_and_port(authority)?, path))).ok_or_else(|| anyhow::anyhow!("the address is not a usable https:// one"))?; // (never the address itself in a log: a calendar's can hold its key)
    let (host, port) = host;
    let (host_w, path_w) = (crate::wide::wide(host), crate::wide::wide(path));
    let started = std::time::Instant::now();
    unsafe {
        let agent = w!("rustyfiles-dock");
        let mut session = WinHttpOpen(agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        if session.is_null() {
            // before Windows 8.1 there is no automatic proxy mode
            session = WinHttpOpen(agent, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, PCWSTR::null(), PCWSTR::null(), 0);
        }
        let session = nonnull(session, "WinHttpOpen")?;
        let t = timeout_ms.min(i32::MAX as u32) as i32;
        WinHttpSetTimeouts(session.0, t, t, t, t)?;
        let connection = nonnull(WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0), "WinHttpConnect")?;
        let request = nonnull(
            WinHttpOpenRequest(connection.0, w!("GET"), PCWSTR(path_w.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE),
            "WinHttpOpenRequest",
        )?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())?;
        let mut status = 0u32;
        let mut len = size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )?;
        anyhow::ensure!(status == 200, "{host} answered {status}");
        let mut body: Vec<u8> = Vec::new();
        let total_limit = Duration::from_millis(timeout_ms as u64 * 3);
        loop {
            anyhow::ensure!(started.elapsed() < total_limit, "{host} answered too slowly");
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail)?;
            if avail == 0 {
                break;
            }
            let at = body.len();
            anyhow::ensure!(at + avail as usize <= max_body, "the answer of {host} is too big");
            body.resize(at + avail as usize, 0);
            let mut got = 0u32;
            WinHttpReadData(request.0, body[at..].as_mut_ptr() as *mut _, avail, &mut got)?;
            body.truncate(at + got as usize);
            if got == 0 {
                break;
            }
        }
        Ok(String::from_utf8(body)?)
    }
}

/// What the dock holds for the weather: the city the user typed and the place it was found at (asked once per city, not every 30
/// minutes).
#[derive(Clone, Debug, Default)]
pub struct WeatherFeed {
    city: String,
    place: Option<Place>,
}

impl WeatherFeed {
    pub fn new(city: &str) -> WeatherFeed {
        WeatherFeed { city: city.trim().to_string(), place: None }
    }

    pub fn city(&self) -> &str {
        &self.city
    }

    /// The user changed the city: the old place is forgotten.
    pub fn set_city(&mut self, city: &str) {
        let city = city.trim();
        if city != self.city {
            self.city = city.to_string();
            self.place = None;
        }
    }

    /// Whether a refresh would ask anything at all: only with a city.
    pub fn active(&self) -> bool {
        !self.city.is_empty()
    }

    /// One refresh with `get` as the HTTP (so a test can count the requests). `Ok(None)` for an empty city (no request was made) or
    /// a city the geocoder does not know.
    pub fn refresh_with(&mut self, get: &mut dyn FnMut(&str) -> anyhow::Result<String>) -> anyhow::Result<Option<Observation>> {
        if !self.active() {
            return Ok(None);
        }
        if self.place.is_none() {
            match parse_geocode(&get(&geocode_url(&self.city))?)? {
                Some(p) => self.place = Some(p),
                None => return Ok(None),
            }
        }
        let Some(p) = &self.place else { return Ok(None) };
        let obs = parse_current(&get(&forecast_url(p.latitude, p.longitude))?)?;
        Ok(Some(obs))
    }

    /// One refresh over the network. Blocks.
    pub fn refresh(&mut self) -> anyhow::Result<Option<Observation>> {
        self.refresh_with(&mut |u| http_get(u, TIMEOUT_MS))
    }

    /// [`WeatherFeed::refresh`] for the dock: a failure shows nothing and is logged (and the place is asked again next time, in
    /// case it was the geocoding that failed). The outcome tells the caller how soon to try again.
    pub fn poll(&mut self) -> Outcome {
        let result = self.refresh();
        let outcome = outcome_of(&result);
        match &result {
            Ok(None) if self.active() => log::info!("weather: no place named {:?}", self.city),
            Err(e) => log::warn!("weather: {e:#}"),
            _ => {}
        }
        outcome
    }
}

/// How one refresh ended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    /// The weather right now.
    Weather(Observation),
    /// The geocoder does not know the city. Asking again soon will not change that: only a different city (or a long wait) will.
    UnknownPlace,
    /// The network, the service or its answer failed.
    Failed,
}

impl Outcome {
    /// The observation, if there is one.
    pub fn observation(&self) -> Option<Observation> {
        match self {
            Outcome::Weather(o) => Some(*o),
            _ => None,
        }
    }
}

/// What a refresh's result means for the caller. (An empty city also gives `Ok(None)`; the caller never polls without a city.)
pub fn outcome_of(result: &anyhow::Result<Option<Observation>>) -> Outcome {
    match result {
        Ok(Some(o)) => Outcome::Weather(*o),
        Ok(None) => Outcome::UnknownPlace,
        Err(_) => Outcome::Failed,
    }
}

// ---------------------------------------------------------------- Full forecast & multi-city geocoding (Weather flyout + Prayer Times)

/// Rich geocoding hit with region and country for city search and prayer location labels.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoPlace {
    pub name: String,
    pub admin1: String,
    pub country: String,
    pub country_code: String,
    pub latitude: f64,
    pub longitude: f64,
}

impl GeoPlace {
    /// "Ontario, Canada" / "Türkiye".
    pub fn subtitle(&self) -> String {
        match (self.admin1.trim(), self.country.trim()) {
            ("", "") => String::new(),
            ("", c) => c.to_string(),
            (a, "") => a.to_string(),
            (a, c) if a.eq_ignore_ascii_case(c) => c.to_string(),
            (a, c) => format!("{a}, {c}"),
        }
    }

    /// "Collo — Algeria" or "مكة المكرمة — السعودية".
    pub fn display_dash(&self) -> String {
        let name = self.name.trim();
        let country = self.country.trim();
        if country.is_empty() || name.eq_ignore_ascii_case(country) {
            name.to_string()
        } else {
            format!("{name} — {country}")
        }
    }
}

/// One hourly data point across the 10-day forecast window.
#[derive(Clone, Debug, PartialEq)]
pub struct HourlyPoint {
    /// ISO local timestamp from Open-Meteo, e.g. `"2026-11-14T15:00"`.
    pub time: String,
    /// `"15:00"`.
    pub hour_label: String,
    /// `"2026-11-14"`.
    pub date_key: String,
    pub temp_c: f32,
    pub feels_c: f32,
    pub code: u8,
    pub is_day: bool,
    pub precip_prob: u8,
    pub precip_mm: f32,
    pub wind_kmh: f32,
    pub gusts_kmh: f32,
    pub uv_index: f32,
}

/// One daily summary in the 10-day forecast.
#[derive(Clone, Debug, PartialEq)]
pub struct DailyPoint {
    /// `"2026-11-14"`.
    pub date: String,
    pub code: u8,
    pub temp_max_c: f32,
    pub temp_min_c: f32,
    pub feels_max_c: f32,
    pub feels_min_c: f32,
    /// `"07:16"`.
    pub sunrise: String,
    /// `"16:12"`.
    pub sunset: String,
    pub uv_max: f32,
    pub precip_sum_mm: f32,
    pub precip_prob_max: u8,
    pub wind_max_kmh: f32,
    pub gusts_max_kmh: f32,
}

/// Complete forecast snapshot for the rich Weather flyout (Next 24h curve, 10-day forecast, Day detail).
#[derive(Clone, Debug, PartialEq)]
pub struct FullForecast {
    pub observation: Observation,
    pub feels_like_c: f32,
    pub humidity: u8,
    pub wind_kmh: f32,
    pub gusts_kmh: f32,
    pub precip_prob: u8,
    pub precip_mm: f32,
    /// `"15:43"` local observation time from Open-Meteo.
    pub updated_time: String,
    /// `"2026-11-14T15:43"`.
    pub current_time_iso: String,
    pub utc_offset_seconds: i32,
    pub hourly: Vec<HourlyPoint>,
    pub daily: Vec<DailyPoint>,
}

impl FullForecast {
    /// The next 24 hourly samples starting at the current hour (for the "Next 24 hours" curve).
    pub fn next_24_hours(&self) -> Vec<&HourlyPoint> {
        if self.hourly.is_empty() {
            return Vec::new();
        }
        let prefix = self.current_time_iso.get(..13).unwrap_or("");
        let start = if !prefix.is_empty() {
            self.hourly
                .iter()
                .position(|h| h.time.get(..13).is_some_and(|p| p >= prefix))
                .unwrap_or(0)
        } else {
            0
        };
        self.hourly.iter().skip(start).take(24).collect()
    }

    /// Hourly samples belonging to a specific day `"YYYY-MM-DD"`.
    pub fn hours_for_day(&self, date: &str) -> Vec<&HourlyPoint> {
        self.hourly.iter().filter(|h| h.date_key == date).collect()
    }

    /// Minimum and maximum temperatures across the entire 10-day forecast (for range bars).
    pub fn global_temp_bounds(&self) -> (f32, f32) {
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for d in &self.daily {
            if d.temp_min_c.is_finite() {
                lo = lo.min(d.temp_min_c);
            }
            if d.temp_max_c.is_finite() {
                hi = hi.max(d.temp_max_c);
            }
        }
        if !lo.is_finite() || !hi.is_finite() || (hi - lo).abs() < 0.5 {
            (self.observation.temp_c - 5.0, self.observation.temp_c + 5.0)
        } else {
            (lo, hi)
        }
    }
}

/// Converts Celsius to display value in Celsius or Fahrenheit.
pub fn convert_temp(temp_c: f32, fahrenheit: bool) -> f32 {
    if fahrenheit { temp_c * 9.0 / 5.0 + 32.0 } else { temp_c }
}

/// Formats temperature as `"12°"` in Celsius or Fahrenheit.
pub fn temp_text_in(temp_c: f32, fahrenheit: bool) -> String {
    temperature_text(convert_temp(temp_c, fahrenheit))
}

/// Formats temperature with unit as `"12°C"` or `"54°F"`.
pub fn temp_unit_text_in(temp_c: f32, fahrenheit: bool) -> String {
    let t = convert_temp(temp_c, fahrenheit);
    if !t.is_finite() {
        return String::new();
    }
    format!("{}°{}", t.round() as i32, if fahrenheit { "F" } else { "C" })
}

/// Multi-hit geocoding search URL (`language`: `"en"` or `"ar"`).
pub fn geocode_search_url(query: &str, count: usize, language: &str) -> String {
    let n = count.clamp(1, 15);
    format!(
        "{GEOCODING}?name={}&count={n}&language={}&format=json",
        percent_encode(query.trim()),
        percent_encode(language.trim()),
    )
}

/// Full 10-day + hourly Open-Meteo forecast URL.
pub fn full_forecast_url(latitude: f64, longitude: f64) -> String {
    format!(
        "{FORECAST}?latitude={latitude:.4}&longitude={longitude:.4}\
         &current=temperature_2m,apparent_temperature,weather_code,is_day,relative_humidity_2m,wind_speed_10m,wind_gusts_10m,precipitation,precipitation_probability\
         &hourly=temperature_2m,apparent_temperature,weather_code,is_day,precipitation_probability,precipitation,wind_speed_10m,wind_gusts_10m,uv_index\
         &daily=weather_code,temperature_2m_max,temperature_2m_min,apparent_temperature_max,apparent_temperature_min,sunrise,sunset,uv_index_max,precipitation_sum,precipitation_probability_max,wind_speed_10m_max,wind_gusts_10m_max\
         &forecast_days=10&timezone=auto"
    )
}

#[derive(Deserialize)]
struct GeoListResponse {
    results: Option<Vec<GeoListHit>>,
}

#[derive(Deserialize)]
struct GeoListHit {
    name: Option<String>,
    admin1: Option<String>,
    country: Option<String>,
    country_code: Option<String>,
    latitude: f64,
    longitude: f64,
}

#[derive(Deserialize)]
struct FullForecastResponse {
    utc_offset_seconds: Option<i32>,
    current: Option<FullCurrent>,
    hourly: Option<FullHourly>,
    daily: Option<FullDaily>,
}

#[derive(Deserialize)]
struct FullCurrent {
    time: Option<String>,
    temperature_2m: Option<f64>,
    apparent_temperature: Option<f64>,
    weather_code: Option<i64>,
    is_day: Option<i64>,
    relative_humidity_2m: Option<f64>,
    wind_speed_10m: Option<f64>,
    wind_gusts_10m: Option<f64>,
    precipitation: Option<f64>,
    precipitation_probability: Option<f64>,
}

#[derive(Deserialize)]
struct FullHourly {
    time: Option<Vec<String>>,
    temperature_2m: Option<Vec<Option<f64>>>,
    apparent_temperature: Option<Vec<Option<f64>>>,
    weather_code: Option<Vec<Option<i64>>>,
    is_day: Option<Vec<Option<i64>>>,
    precipitation_probability: Option<Vec<Option<f64>>>,
    precipitation: Option<Vec<Option<f64>>>,
    wind_speed_10m: Option<Vec<Option<f64>>>,
    wind_gusts_10m: Option<Vec<Option<f64>>>,
    uv_index: Option<Vec<Option<f64>>>,
}

#[derive(Deserialize)]
struct FullDaily {
    time: Option<Vec<String>>,
    weather_code: Option<Vec<Option<i64>>>,
    temperature_2m_max: Option<Vec<Option<f64>>>,
    temperature_2m_min: Option<Vec<Option<f64>>>,
    apparent_temperature_max: Option<Vec<Option<f64>>>,
    apparent_temperature_min: Option<Vec<Option<f64>>>,
    sunrise: Option<Vec<Option<String>>>,
    sunset: Option<Vec<Option<String>>>,
    uv_index_max: Option<Vec<Option<f64>>>,
    precipitation_sum: Option<Vec<Option<f64>>>,
    precipitation_probability_max: Option<Vec<Option<f64>>>,
    wind_speed_10m_max: Option<Vec<Option<f64>>>,
    wind_gusts_10m_max: Option<Vec<Option<f64>>>,
}

fn time_hhmm(iso: &str) -> String {
    iso.split('T').nth(1).and_then(|t| t.get(..5)).unwrap_or(iso).to_string()
}

fn date_part(iso: &str) -> String {
    iso.split('T').next().unwrap_or(iso).to_string()
}

/// Parses a list of rich geocoding places from Open-Meteo JSON.
pub fn parse_geocode_list(json: &str) -> anyhow::Result<Vec<GeoPlace>> {
    let r: GeoListResponse = serde_json::from_str(json)?;
    Ok(r.results
        .unwrap_or_default()
        .into_iter()
        .filter(|h| h.latitude.is_finite() && h.longitude.is_finite() && h.latitude.abs() <= 90.0 && h.longitude.abs() <= 180.0)
        .map(|h| GeoPlace {
            name: h.name.unwrap_or_default(),
            admin1: h.admin1.unwrap_or_default(),
            country: h.country.unwrap_or_default(),
            country_code: h.country_code.unwrap_or_default(),
            latitude: h.latitude,
            longitude: h.longitude,
        })
        .filter(|p| !p.name.is_empty())
        .collect())
}

/// Parses a full 10-day + hourly Open-Meteo forecast JSON response.
pub fn parse_full_forecast(json: &str) -> anyhow::Result<FullForecast> {
    let r: FullForecastResponse = serde_json::from_str(json)?;
    let c = r.current.ok_or_else(|| anyhow::anyhow!("the answer has no current weather"))?;
    let temp = c.temperature_2m.ok_or_else(|| anyhow::anyhow!("the answer has no temperature"))?;
    let code = c.weather_code.ok_or_else(|| anyhow::anyhow!("the answer has no weather code"))?;
    anyhow::ensure!(temp.is_finite() && (-100.0..=70.0).contains(&temp), "temperature {temp} out of range");

    let observation = Observation {
        temp_c: temp as f32,
        code: u8::try_from(code).unwrap_or(u8::MAX),
        is_day: c.is_day.unwrap_or(1) != 0,
    };
    let current_time_iso = c.time.unwrap_or_default();
    let updated_time = time_hhmm(&current_time_iso);

    let mut hourly = Vec::new();
    if let Some(h) = r.hourly {
        let times = h.time.unwrap_or_default();
        let temps = h.temperature_2m.unwrap_or_default();
        let feels = h.apparent_temperature.unwrap_or_default();
        let codes = h.weather_code.unwrap_or_default();
        let days = h.is_day.unwrap_or_default();
        let pprob = h.precipitation_probability.unwrap_or_default();
        let pmm = h.precipitation.unwrap_or_default();
        let winds = h.wind_speed_10m.unwrap_or_default();
        let gusts = h.wind_gusts_10m.unwrap_or_default();
        let uvs = h.uv_index.unwrap_or_default();
        for (i, t) in times.into_iter().enumerate() {
            let tc = temps.get(i).and_then(|v| *v).unwrap_or(temp) as f32;
            let fc = feels.get(i).and_then(|v| *v).unwrap_or(f64::from(tc)) as f32;
            let wc = codes.get(i).and_then(|v| *v).and_then(|v| u8::try_from(v).ok()).unwrap_or(observation.code);
            let is_day = days.get(i).and_then(|v| *v).unwrap_or(1) != 0;
            let pp = pprob.get(i).and_then(|v| *v).unwrap_or(0.0).clamp(0.0, 100.0).round() as u8;
            let pm = pmm.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let w = winds.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let g = gusts.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let uv = uvs.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            hourly.push(HourlyPoint {
                hour_label: time_hhmm(&t),
                date_key: date_part(&t),
                time: t,
                temp_c: tc,
                feels_c: fc,
                code: wc,
                is_day,
                precip_prob: pp,
                precip_mm: pm,
                wind_kmh: w,
                gusts_kmh: g,
                uv_index: uv,
            });
        }
    }

    let mut daily = Vec::new();
    if let Some(d) = r.daily {
        let dates = d.time.unwrap_or_default();
        let codes = d.weather_code.unwrap_or_default();
        let tmax = d.temperature_2m_max.unwrap_or_default();
        let tmin = d.temperature_2m_min.unwrap_or_default();
        let fmax = d.apparent_temperature_max.unwrap_or_default();
        let fmin = d.apparent_temperature_min.unwrap_or_default();
        let sunrises = d.sunrise.unwrap_or_default();
        let sunsets = d.sunset.unwrap_or_default();
        let uvs = d.uv_index_max.unwrap_or_default();
        let psums = d.precipitation_sum.unwrap_or_default();
        let pprobs = d.precipitation_probability_max.unwrap_or_default();
        let winds = d.wind_speed_10m_max.unwrap_or_default();
        let gusts = d.wind_gusts_10m_max.unwrap_or_default();
        for (i, date) in dates.into_iter().enumerate() {
            let hi = tmax.get(i).and_then(|v| *v).unwrap_or(temp) as f32;
            let lo = tmin.get(i).and_then(|v| *v).unwrap_or(temp) as f32;
            let fhi = fmax.get(i).and_then(|v| *v).unwrap_or(f64::from(hi)) as f32;
            let flo = fmin.get(i).and_then(|v| *v).unwrap_or(f64::from(lo)) as f32;
            let wc = codes.get(i).and_then(|v| *v).and_then(|v| u8::try_from(v).ok()).unwrap_or(observation.code);
            let sr = sunrises.get(i).and_then(|v| v.as_deref()).map(time_hhmm).unwrap_or_default();
            let ss = sunsets.get(i).and_then(|v| v.as_deref()).map(time_hhmm).unwrap_or_default();
            let uv = uvs.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let ps = psums.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let pp = pprobs.get(i).and_then(|v| *v).unwrap_or(0.0).clamp(0.0, 100.0).round() as u8;
            let w = winds.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            let g = gusts.get(i).and_then(|v| *v).unwrap_or(0.0).max(0.0) as f32;
            daily.push(DailyPoint {
                date,
                code: wc,
                temp_max_c: hi,
                temp_min_c: lo,
                feels_max_c: fhi,
                feels_min_c: flo,
                sunrise: sr,
                sunset: ss,
                uv_max: uv,
                precip_sum_mm: ps,
                precip_prob_max: pp,
                wind_max_kmh: w,
                gusts_max_kmh: g,
            });
        }
    }

    let current_precip_prob = c
        .precipitation_probability
        .map(|v| v.clamp(0.0, 100.0).round() as u8)
        .or_else(|| daily.first().map(|d| d.precip_prob_max))
        .unwrap_or(0);

    Ok(FullForecast {
        observation,
        feels_like_c: c.apparent_temperature.unwrap_or(temp) as f32,
        humidity: c.relative_humidity_2m.unwrap_or(0.0).clamp(0.0, 100.0).round() as u8,
        wind_kmh: c.wind_speed_10m.unwrap_or(0.0).max(0.0) as f32,
        gusts_kmh: c.wind_gusts_10m.unwrap_or(0.0).max(0.0) as f32,
        precip_prob: current_precip_prob,
        precip_mm: c.precipitation.unwrap_or(0.0).max(0.0) as f32,
        updated_time,
        current_time_iso,
        utc_offset_seconds: r.utc_offset_seconds.unwrap_or(0),
        hourly,
        daily,
    })
}

/// Fetches a full 10-day + hourly forecast from Open-Meteo. Blocks — call on a worker thread.
pub fn fetch_full_forecast(latitude: f64, longitude: f64) -> anyhow::Result<FullForecast> {
    let body = http_get(&full_forecast_url(latitude, longitude), TIMEOUT_MS)?;
    parse_full_forecast(&body)
}

/// Searches cities via Open-Meteo Geocoding (`language`: `"en"`, `"ar"`, etc.). Blocks — call on a worker thread.
pub fn search_cities(query: &str, count: usize, language: &str) -> anyhow::Result<Vec<GeoPlace>> {
    let q = query.trim();
    if q.len() < 2 {
        return Ok(Vec::new());
    }
    let body = http_get(&geocode_search_url(q, count, language), TIMEOUT_MS)?;
    parse_geocode_list(&body)
}

/// Looks up the best matching city with region & country metadata. Blocks — call on a worker thread.
pub fn geocode_city_full(city: &str, language: &str) -> anyhow::Result<Option<GeoPlace>> {
    let q = city.trim();
    if q.is_empty() {
        return Ok(None);
    }
    let body = http_get(&geocode_search_url(q, 1, language), TIMEOUT_MS)?;
    Ok(parse_geocode_list(&body)?.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEO: &str = r#"{"results":[{"id":315202,"name":"Erzincan","latitude":39.75,"longitude":39.5,"elevation":1180.0,"feature_code":"PPLA","country_code":"TR","admin1":"Erzincan","country":"Türkiye"},{"id":1,"name":"Other","latitude":1.0,"longitude":2.0}],"generationtime_ms":0.6}"#;
    const FORECAST_JSON: &str = r#"{"latitude":39.75,"longitude":39.5,"timezone":"Europe/Istanbul","current_units":{"temperature_2m":"°C"},"current":{"time":"2026-11-12T14:00","interval":900,"temperature_2m":12.3,"weather_code":3,"is_day":1}}"#;

    #[test]
    fn geocode_answer_gives_the_first_place() {
        let p = parse_geocode(GEO).unwrap().unwrap();
        assert_eq!(p, Place { name: "Erzincan".into(), latitude: 39.75, longitude: 39.5 });
    }

    #[test]
    fn an_unknown_city_has_no_results_key() {
        assert_eq!(parse_geocode(r#"{"generationtime_ms":0.4}"#).unwrap(), None);
        assert_eq!(parse_geocode(r#"{"results":[]}"#).unwrap(), None);
        // a place with coordinates that cannot exist is not a place
        assert_eq!(parse_geocode(r#"{"results":[{"name":"x","latitude":123.0,"longitude":0.0}]}"#).unwrap(), None);
        assert!(parse_geocode("<html>").is_err());
    }

    #[test]
    fn forecast_answer_gives_temperature_code_and_daylight() {
        let o = parse_current(FORECAST_JSON).unwrap();
        assert_eq!(o, Observation { temp_c: 12.3, code: 3, is_day: true });
        assert_eq!(o.text(), "12°");
        let night = parse_current(r#"{"current":{"temperature_2m":-3.6,"weather_code":71,"is_day":0}}"#).unwrap();
        assert!(!night.is_day);
        assert_eq!(night.text(), "-4°");
        // a missing is_day means day, not a failure
        assert!(parse_current(r#"{"current":{"temperature_2m":5.0,"weather_code":0}}"#).unwrap().is_day);
    }

    #[test]
    fn broken_forecasts_are_errors() {
        assert!(parse_current(r#"{"latitude":1}"#).is_err());
        assert!(parse_current(r#"{"current":{"weather_code":1}}"#).is_err());
        assert!(parse_current(r#"{"current":{"temperature_2m":null,"weather_code":1}}"#).is_err());
        assert!(parse_current(r#"{"current":{"temperature_2m":12.0}}"#).is_err());
        assert!(parse_current(r#"{"current":{"temperature_2m":999.0,"weather_code":1}}"#).is_err());
        assert!(parse_current("").is_err());
        // a code that is not a WMO code still parses; the mapping falls back to the cloud
        assert_eq!(parse_current(r#"{"current":{"temperature_2m":1.0,"weather_code":1000}}"#).unwrap().code, 255);
    }

    #[test]
    fn temperatures_read_like_the_taskbar_weather() {
        assert_eq!(temperature_text(12.0), "12°");
        assert_eq!(temperature_text(12.5), "13°");
        assert_eq!(temperature_text(-3.0), "-3°");
        assert_eq!(temperature_text(-0.4), "0°");
        assert_eq!(temperature_text(0.0), "0°");
        assert_eq!(temperature_text(f32::NAN), "");
    }

    #[test]
    fn wmo_codes_map_to_conditions() {
        use Condition::*;
        let cases = [
            (0, Clear), (1, MainlyClear), (2, PartlyCloudy), (3, Overcast), (45, Fog), (48, Fog), (51, Drizzle), (53, Drizzle), (55, Drizzle), (56, FreezingRain),
            (57, FreezingRain), (61, Rain), (63, Rain), (65, Rain), (66, FreezingRain), (67, FreezingRain), (71, Snow), (73, Snow), (75, Snow), (77, SnowGrains),
            (80, RainShowers), (81, RainShowers), (82, RainShowers), (85, SnowShowers), (86, SnowShowers), (95, Thunderstorm), (96, ThunderstormHail),
            (99, ThunderstormHail), (4, Unknown), (44, Unknown), (100, Unknown),
        ];
        for (code, want) in cases {
            assert_eq!(condition(code), want, "code {code}");
        }
    }

    #[test]
    fn every_code_has_a_glyph_from_the_icon_font_and_sun_becomes_moon_at_night() {
        for code in 0..=255u8 {
            for day in [true, false] {
                let g = glyph(code, day);
                assert!(('\u{E000}'..='\u{F8FF}').contains(&g), "code {code} day {day}: {g:?} is not a private-use code point");
            }
        }
        assert_eq!(glyph(0, true), '\u{E706}');
        assert_eq!(glyph(0, false), '\u{EC46}');
        assert_eq!(glyph(1, false), '\u{EC46}');
        assert_eq!(glyph(3, true), glyph(3, false), "clouds do not change at night");
        assert_eq!(glyph(61, true), '\u{EB42}');
        assert_eq!(glyph(95, true), '\u{E945}');
        assert_ne!(glyph(61, true), glyph(71, true), "rain and snow differ");
        assert_ne!(glyph(45, true), glyph(3, true), "fog and cloud differ");
    }

    #[test]
    fn urls_are_encoded() {
        assert_eq!(percent_encode("Erzincan"), "Erzincan");
        assert_eq!(percent_encode("İstanbul"), "%C4%B0stanbul");
        assert_eq!(percent_encode("New York"), "New%20York");
        assert_eq!(percent_encode("a&b=c"), "a%26b%3Dc");
        assert_eq!(geocode_url("  Şanlıurfa "), "https://geocoding-api.open-meteo.com/v1/search?name=%C5%9Eanl%C4%B1urfa&count=1&language=en&format=json");
        assert_eq!(
            forecast_url(39.75, 39.5),
            "https://api.open-meteo.com/v1/forecast?latitude=39.7500&longitude=39.5000&current=temperature_2m,weather_code,is_day&timezone=auto"
        );
        assert_eq!(split_https("https://api.open-meteo.com/v1/forecast?x=1"), Some(("api.open-meteo.com", "/v1/forecast?x=1")));
        assert_eq!(split_https("http://api.open-meteo.com/v1"), None);
        assert_eq!(host_and_port("caldav.example.com"), Some(("caldav.example.com", 443)));
        assert_eq!(host_and_port("caldav.example.com:18888"), Some(("caldav.example.com", 18888)));
        assert_eq!(host_and_port("[::1]"), Some(("[::1]", 443)));
        assert_eq!(host_and_port("[::1]:8443"), Some(("[::1]", 8443)));
        assert_eq!(host_and_port("example.com:99999"), None);
    }

    #[test]
    fn a_refresh_ends_as_weather_an_unknown_place_or_a_failure() {
        let obs = Observation { temp_c: 12.0, code: 3, is_day: true };
        assert_eq!(outcome_of(&Ok(Some(obs))), Outcome::Weather(obs));
        assert_eq!(outcome_of(&Ok(None)), Outcome::UnknownPlace);
        assert_eq!(outcome_of(&Err(anyhow::anyhow!("offline"))), Outcome::Failed);
        assert_eq!(Outcome::Weather(obs).observation(), Some(obs));
        assert_eq!(Outcome::UnknownPlace.observation(), None);
        assert_eq!(Outcome::Failed.observation(), None);
    }

    #[test]
    fn an_empty_city_makes_no_request_at_all() {
        let mut calls = 0;
        for city in ["", "   ", "\t\n"] {
            let mut feed = WeatherFeed::new(city);
            assert!(!feed.active());
            let r = feed.refresh_with(&mut |_| {
                calls += 1;
                anyhow::bail!("must not be asked")
            });
            assert!(matches!(r, Ok(None)));
        }
        assert_eq!(calls, 0);
    }

    #[test]
    fn the_place_is_asked_once_and_the_forecast_every_time() {
        let mut urls: Vec<String> = Vec::new();
        let mut feed = WeatherFeed::new(" Erzincan ");
        let mut get = |u: &str| -> anyhow::Result<String> {
            urls.push(u.to_string());
            Ok(if u.contains("geocoding") { GEO.to_string() } else { FORECAST_JSON.to_string() })
        };
        let a = feed.refresh_with(&mut get).unwrap().unwrap();
        let b = feed.refresh_with(&mut get).unwrap().unwrap();
        assert_eq!(a, b);
        assert_eq!(urls.len(), 3, "{urls:?}");
        assert!(urls[0].starts_with(GEOCODING) && urls[0].contains("name=Erzincan&"));
        assert!(urls[1].starts_with(FORECAST) && urls[1].contains("latitude=39.7500"));
        assert_eq!(feed.city(), "Erzincan");
        // a new city is a new geocoding
        feed.set_city("Ankara");
        let mut n = 0;
        let _ = feed.refresh_with(&mut |u| {
            n += 1;
            Ok(if u.contains("geocoding") { GEO.to_string() } else { FORECAST_JSON.to_string() })
        });
        assert_eq!(n, 2);
        // the same city again changes nothing
        feed.set_city(" Ankara ");
        let mut n = 0;
        let _ = feed.refresh_with(&mut |_| {
            n += 1;
            Ok(FORECAST_JSON.to_string())
        });
        assert_eq!(n, 1);
    }

    #[test]
    fn an_unknown_city_and_a_failing_network_show_nothing() {
        let mut feed = WeatherFeed::new("Nowhereville");
        assert!(matches!(feed.refresh_with(&mut |_| Ok(r#"{"generationtime_ms":0.2}"#.into())), Ok(None)));
        let mut feed = WeatherFeed::new("Erzincan");
        assert!(feed.refresh_with(&mut |_| anyhow::bail!("offline")).is_err());
        // after a geocoding failure the place is still unknown, so the next refresh asks for it again
        let mut n = 0;
        let r = feed.refresh_with(&mut |u| {
            n += 1;
            Ok(if u.contains("geocoding") { GEO.to_string() } else { FORECAST_JSON.to_string() })
        });
        assert!(r.unwrap().is_some());
        assert_eq!(n, 2);
    }

    #[test]
    fn a_non_https_url_is_refused_before_any_connection() {
        assert!(http_get("http://api.open-meteo.com/v1/forecast", 100).is_err());
        assert!(http_get("ftp://x/y", 100).is_err());
        assert!(http_get("https://", 100).is_err());
    }

    #[test]
    fn fahrenheit_conversion_rounds_and_formats() {
        let o = |temp_c| Observation { temp_c, code: 0, is_day: true };
        assert_eq!(o(0.0).text_in(false), "0°");
        assert_eq!(o(0.0).text_in(true), "32°");
        assert_eq!(o(100.0).text_in(true), "212°");
        assert_eq!(o(-40.0).text_in(true), "-40°");
        assert_eq!(o(20.0).text_in(true), "68°");
        assert_eq!(o(-17.8).text_in(true), "0°");
    }

    #[test]
    fn full_forecast_and_geocode_list_parse_cleanly() {
        let places = parse_geocode_list(GEO).unwrap();
        assert_eq!(places.len(), 2);
        assert_eq!(places[0].name, "Erzincan");
        assert_eq!(places[0].country, "Türkiye");
        assert_eq!(places[0].subtitle(), "Erzincan, Türkiye");
        assert_eq!(places[0].display_dash(), "Erzincan — Türkiye");

        let full_json = r#"{
            "utc_offset_seconds": -18000,
            "current": {
                "time": "2026-11-14T15:00",
                "temperature_2m": 4.2,
                "apparent_temperature": -1.1,
                "weather_code": 3,
                "is_day": 1,
                "relative_humidity_2m": 78,
                "wind_speed_10m": 14.5,
                "wind_gusts_10m": 26.0,
                "precipitation": 0.2,
                "precipitation_probability": 12
            },
            "hourly": {
                "time": ["2026-11-14T14:00", "2026-11-14T15:00", "2026-11-14T18:00"],
                "temperature_2m": [3.0, 4.2, 5.0],
                "apparent_temperature": [-2.0, -1.1, 0.5],
                "weather_code": [3, 3, 2],
                "is_day": [1, 1, 0],
                "precipitation_probability": [6, 12, 8],
                "precipitation": [0.0, 0.2, 0.0],
                "wind_speed_10m": [10.0, 14.5, 9.0],
                "wind_gusts_10m": [18.0, 26.0, 15.0],
                "uv_index": [0.7, 0.4, 0.0]
            },
            "daily": {
                "time": ["2026-11-14", "2026-11-15"],
                "weather_code": [3, 61],
                "temperature_2m_max": [5.0, 12.0],
                "temperature_2m_min": [1.0, 4.0],
                "apparent_temperature_max": [3.0, 10.0],
                "apparent_temperature_min": [-3.0, 1.0],
                "sunrise": ["2026-11-14T07:16", "2026-11-15T07:17"],
                "sunset": ["2026-11-14T16:12", "2026-11-15T16:11"],
                "uv_index_max": [0.7, 1.4],
                "precipitation_sum": [0.2, 4.8],
                "precipitation_probability_max": [12, 88],
                "wind_speed_10m_max": [15.0, 22.0],
                "wind_gusts_10m_max": [28.0, 41.0]
            }
        }"#;
        let f = parse_full_forecast(full_json).unwrap();
        assert_eq!(f.updated_time, "15:00");
        assert_eq!(f.observation.text(), "4°");
        assert_eq!(f.precip_prob, 12);
        assert_eq!(f.humidity, 78);
        assert_eq!(f.next_24_hours().len(), 2, "starts at current hour 15:00");
        assert_eq!(f.hours_for_day("2026-11-14").len(), 3);
        assert_eq!(f.daily.len(), 2);
        assert_eq!(f.daily[0].sunrise, "07:16");
        assert_eq!(f.daily[0].sunset, "16:12");
        assert_eq!(f.global_temp_bounds(), (1.0, 12.0));
        assert_eq!(temp_unit_text_in(36.0, false), "36°C");
        assert_eq!(temp_unit_text_in(0.0, true), "32°F");
    }
}
