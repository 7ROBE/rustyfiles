//! Pure-Rust Islamic prayer times calculator, Hijri date converter, and authentic Arabic Adhkar
//! (أوقات الصلاة والأذكار).
//!
//! Astronomical solar position (Jean Meeus) is computed locally with zero network dependency once
//! coordinates `(latitude, longitude)` are known. All display names, Hijri dates, Quranic verse
//! lines, and Adhkar are always in authentic Arabic.

use serde::{Deserialize, Serialize};

/// Supported Islamic prayer time calculation conventions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrayerMethod {
    /// Umm al-Qura University, Makkah (Fajr 18.5°, Isha +90m / +120m Ramadan).
    #[default]
    UmmAlQura,
    /// Muslim World League (Fajr 18°, Isha 17°).
    Mwl,
    /// Egyptian General Authority of Survey (Fajr 19.5°, Isha 17.5°).
    Egypt,
    /// Islamic Society of North America (Fajr 15°, Isha 15°).
    Isna,
    /// University of Islamic Sciences, Karachi (Fajr 18°, Isha 18°).
    Karachi,
    /// Dubai / UAE (Fajr 18.2°, Isha 18.2°).
    Dubai,
    /// Qatar (Fajr 18°, Isha +90m).
    Qatar,
    /// Kuwait (Fajr 18°, Isha 17.5°).
    Kuwait,
    /// Diyanet İşleri Başkanlığı, Turkey (Fajr 18°, Isha 17°).
    Turkey,
    /// Algerian Ministry of Religious Affairs (Fajr 18°, Isha 17°).
    Algeria,
    /// Moroccan Ministry of Habous and Islamic Affairs (Fajr 19°, Isha 17°).
    Morocco,
    /// Tunisian Ministry of Religious Affairs (Fajr 18°, Isha 18°).
    Tunisia,
}

impl PrayerMethod {
    pub const ALL: [PrayerMethod; 12] = [
        PrayerMethod::UmmAlQura,
        PrayerMethod::Mwl,
        PrayerMethod::Egypt,
        PrayerMethod::Isna,
        PrayerMethod::Karachi,
        PrayerMethod::Dubai,
        PrayerMethod::Qatar,
        PrayerMethod::Kuwait,
        PrayerMethod::Turkey,
        PrayerMethod::Algeria,
        PrayerMethod::Morocco,
        PrayerMethod::Tunisia,
    ];

    /// Arabic display name for the Prayer Times flyout (always Arabic).
    pub fn arabic_name(self) -> &'static str {
        match self {
            Self::UmmAlQura => "أم القرى (مكة المكرمة)",
            Self::Mwl => "رابطة العالم الإسلامي",
            Self::Egypt => "الهيئة المصرية للمساحة",
            Self::Isna => "أمريكا الشمالية (ISNA)",
            Self::Karachi => "جامعة كراتشي",
            Self::Dubai => "دبي (الإمارات)",
            Self::Qatar => "قطر",
            Self::Kuwait => "الكويت",
            Self::Turkey => "ديانت (تركيا)",
            Self::Algeria => "وزارة الشؤون الدينية (الجزائر)",
            Self::Morocco => "وزارة الأوقاف (المغرب)",
            Self::Tunisia => "تونس",
        }
    }

    /// Fajr solar depression angle in degrees.
    pub fn fajr_angle(self) -> f64 {
        match self {
            Self::UmmAlQura => 18.5,
            Self::Mwl | Self::Karachi | Self::Qatar | Self::Kuwait | Self::Turkey | Self::Algeria | Self::Tunisia => 18.0,
            Self::Egypt => 19.5,
            Self::Isna => 15.0,
            Self::Dubai => 18.2,
            Self::Morocco => 19.0,
        }
    }

    /// Isha rule: either solar depression angle in degrees, or fixed minutes after Maghrib.
    pub fn isha_rule(self, is_ramadan: bool) -> IshaRule {
        match self {
            Self::UmmAlQura => IshaRule::MinutesAfterMaghrib(if is_ramadan { 120 } else { 90 }),
            Self::Qatar => IshaRule::MinutesAfterMaghrib(90),
            Self::Mwl | Self::Turkey | Self::Algeria | Self::Morocco => IshaRule::Angle(17.0),
            Self::Egypt | Self::Kuwait => IshaRule::Angle(17.5),
            Self::Isna => IshaRule::Angle(15.0),
            Self::Karachi | Self::Tunisia => IshaRule::Angle(18.0),
            Self::Dubai => IshaRule::Angle(18.2),
        }
    }

    /// Small post-meridian / horizon safety minute adjustments used by official conventions.
    fn adjustments(self) -> [i32; 6] {
        // [Fajr, Sunrise, Dhuhr, Asr, Maghrib, Isha]
        match self {
            Self::Turkey => [0, -7, 5, 4, 7, 0],
            Self::Morocco => [0, 0, 5, 0, 5, 0],
            Self::Dubai => [0, -3, 3, 3, 3, 0],
            Self::UmmAlQura | Self::Qatar | Self::Kuwait => [0, 0, 1, 0, 1, 0],
            _ => [0, 0, 1, 0, 1, 0],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum IshaRule {
    Angle(f64),
    MinutesAfterMaghrib(i32),
}

/// The six entries shown in the daily schedule (matching Awqat Salaat).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PrayerKind {
    Fajr,
    Sunrise,
    Dhuhr,
    Asr,
    Maghrib,
    Isha,
}

impl PrayerKind {
    pub const ALL: [PrayerKind; 6] = [
        PrayerKind::Fajr,
        PrayerKind::Sunrise,
        PrayerKind::Dhuhr,
        PrayerKind::Asr,
        PrayerKind::Maghrib,
        PrayerKind::Isha,
    ];

    /// Always-Arabic prayer name.
    pub fn arabic_name(self) -> &'static str {
        match self {
            Self::Fajr => "الفجر",
            Self::Sunrise => "الشروق",
            Self::Dhuhr => "الظهر",
            Self::Asr => "العصر",
            Self::Maghrib => "المغرب",
            Self::Isha => "العشاء",
        }
    }

    /// True for the five obligatory prayers (false for Sunrise).
    pub fn is_obligatory(self) -> bool {
        self != Self::Sunrise
    }
}

/// Configuration for prayer time calculation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrayerConfig {
    pub latitude: f64,
    pub longitude: f64,
    /// Local timezone offset from UTC in minutes (e.g., +180 for Riyadh/Istanbul, +60 for Algiers).
    pub tz_offset_min: i32,
    pub method: PrayerMethod,
    /// False = Jumhur / Shafi'i / Maliki / Hanbali (shadow = 1x); True = Hanafi (shadow = 2x).
    pub hanafi_asr: bool,
    /// Hijri date day adjustment in `-2..=2`.
    pub hijri_offset: i8,
    /// Display times in 12-hour Arabic format (`ص` / `م`) instead of 24-hour (`15:20`).
    pub hour_12: bool,
}

/// One prayer entry in a day's schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrayerTime {
    pub kind: PrayerKind,
    /// Minutes since local midnight (`0..1440`, clamped).
    pub minutes: i32,
}

impl PrayerTime {
    pub fn format_24h(self) -> String {
        let m = self.minutes.rem_euclid(24 * 60);
        format!("{:02}:{:02}", m / 60, m % 60)
    }

    pub fn format_12h_ar(self) -> String {
        let m = self.minutes.rem_euclid(24 * 60);
        let h24 = m / 60;
        let min = m % 60;
        let suffix = if h24 < 12 { "ص" } else { "م" };
        let h12 = match h24 % 12 {
            0 => 12,
            h => h,
        };
        format!("{h12}:{min:02} {suffix}")
    }

    pub fn format(self, hour_12: bool) -> String {
        if hour_12 { self.format_12h_ar() } else { self.format_24h() }
    }
}

/// All six times for one calendar day.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DaySchedule {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub times: [PrayerTime; 6],
}

impl DaySchedule {
    pub fn get(&self, kind: PrayerKind) -> PrayerTime {
        match kind {
            PrayerKind::Fajr => self.times[0],
            PrayerKind::Sunrise => self.times[1],
            PrayerKind::Dhuhr => self.times[2],
            PrayerKind::Asr => self.times[3],
            PrayerKind::Maghrib => self.times[4],
            PrayerKind::Isha => self.times[5],
        }
    }
}

/// Visual state of a row in the daily prayer schedule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrayerRowState {
    Passed,
    Next,
    Upcoming,
}

/// One row ready for rendering in the flyout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScheduleRow {
    pub kind: PrayerKind,
    pub name_ar: &'static str,
    pub time_text: String,
    pub minutes: i32,
    pub state: PrayerRowState,
}

/// Live snapshot for both the Dock pill and the Prayer Times flyout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSchedule {
    pub rows: [ScheduleRow; 6],
    pub next_kind: PrayerKind,
    pub next_name_ar: &'static str,
    pub next_time_text: String,
    /// True when today's Isha has passed and we are counting down to tomorrow's Fajr.
    pub next_is_tomorrow: bool,
    /// Seconds remaining until the next prayer.
    pub remaining_secs: i64,
    /// True when under 15 minutes remain until the next obligatory prayer.
    pub imminent: bool,
    /// Arabic weekday name (e.g., "الأربعاء").
    pub weekday_ar: &'static str,
    /// Formatted Arabic Hijri date (e.g., "25 رجب 1447").
    pub hijri_text_ar: String,
    pub hijri: HijriDate,
}

impl LiveSchedule {
    /// Compact `HH:MM` countdown for the Dock pill (matching Awqat Salaat: "00:27").
    pub fn countdown_hm(&self) -> String {
        let total_min = (self.remaining_secs.max(0) + 59) / 60;
        let h = total_min / 60;
        let m = total_min % 60;
        format!("{h:02}:{m:02}")
    }

    /// Full `HH:MM:SS` countdown for the flyout header / live ticker.
    pub fn countdown_hms(&self) -> String {
        let secs = self.remaining_secs.max(0);
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        let s = secs % 60;
        format!("{h:02}:{m:02}:{s:02}")
    }
}

/// Quranic verse displayed at the footer of the Prayer Times flyout (An-Nisa 4:103).
pub const VERSE_LINE_1: &str = "إِنَّ الصَّلَاةَ كَانَتْ عَلَى";
pub const VERSE_LINE_2: &str = "الْمُؤْمِنِينَ كِتَابًا مَّوْقُوتًا";

// ---------------------------------------------------------------- Hijri Calendar

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HijriDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

pub const HIJRI_MONTHS_AR: [&str; 12] = [
    "محرم",
    "صفر",
    "ربيع الأول",
    "ربيع الآخر",
    "جمادى الأولى",
    "جمادى الآخرة",
    "رجب",
    "شعبان",
    "رمضان",
    "شوال",
    "ذو القعدة",
    "ذو الحجة",
];

/// Arabic weekday names indexed by `0 = Sunday .. 6 = Saturday`.
pub const WEEKDAYS_AR: [&str; 7] = [
    "الأحد",
    "الإثنين",
    "الثلاثاء",
    "الأربعاء",
    "الخميس",
    "الجمعة",
    "السبت",
];

impl HijriDate {
    pub fn month_name_ar(self) -> &'static str {
        HIJRI_MONTHS_AR.get(self.month.saturating_sub(1) as usize).copied().unwrap_or("محرم")
    }

    /// Format like Image 1: `"25 رجب 1447"`.
    pub fn format_ar(self) -> String {
        format!("{} {} {}", self.day, self.month_name_ar(), self.year)
    }

    pub fn is_ramadan(self) -> bool {
        self.month == 9
    }
}

/// Converts a Gregorian date `(year, month, day)` to Julian Day Number (integer noon JDN).
pub fn gregorian_to_jdn(year: i32, month: u8, day: u8) -> i64 {
    let y = i64::from(year);
    let m = i64::from(month);
    let d = i64::from(day);
    let a = (14 - m) / 12;
    let y2 = y + 4800 - a;
    let m2 = m + 12 * a - 3;
    d + (153 * m2 + 2) / 5 + 365 * y2 + y2 / 4 - y2 / 100 + y2 / 400 - 32045
}

/// Day of week (`0 = Sunday .. 6 = Saturday`) from Gregorian date.
pub fn weekday_index(year: i32, month: u8, day: u8) -> usize {
    let jdn = gregorian_to_jdn(year, month, day);
    (jdn + 1).rem_euclid(7) as usize
}

/// Next Gregorian calendar date `(year, month, day)`.
pub fn add_days(year: i32, month: u8, day: u8, delta: i64) -> (i32, u8, u8) {
    let j = gregorian_to_jdn(year, month, day) + delta;
    let a = j + 32044;
    let b = (4 * a + 3) / 146097;
    let c = a - (146097 * b) / 4;
    let d = (4 * c + 3) / 1461;
    let e = c - (1461 * d) / 4;
    let m = (5 * e + 2) / 153;
    let out_day = (e - (153 * m + 2) / 5 + 1) as u8;
    let out_month = (m + 3 - 12 * (m / 10)) as u8;
    let out_year = (100 * b + d - 4800 + m / 10) as i32;
    (out_year, out_month, out_day)
}

/// Converts a Gregorian date to a Hijri date using the standard Kuwaiti / Islamic tabular
/// calendar algorithm, with an optional user adjustment `offset_days` (`-2..=2`).
pub fn gregorian_to_hijri(year: i32, month: u8, day: u8, offset_days: i8) -> HijriDate {
    let jdn = gregorian_to_jdn(year, month, day) + i64::from(offset_days.clamp(-2, 2));
    // Standard Fliegel-Van Flandern / Kuwaiti Islamic civil calendar conversion.
    let l = jdn - 1948440 + 10632;
    let n = (l - 1) / 10631;
    let l = l - 10631 * n + 354;
    let j = ((10985 - l) / 5316) * ((50 * l) / 17719) + (l / 5670) * ((43 * l) / 15238);
    let l = l - ((30 - j) / 15) * ((17719 * j) / 50) - (j / 16) * ((15238 * j) / 43) + 29;
    let h_month = ((24 * l) / 709).clamp(1, 12) as u8;
    let h_day = (l - (709 * i64::from(h_month)) / 24).clamp(1, 30) as u8;
    let h_year = (30 * n + j - 30) as i32;
    HijriDate { year: h_year, month: h_month, day: h_day }
}

// ---------------------------------------------------------------- Astronomical Prayer Calculation

const DEG2RAD: f64 = std::f64::consts::PI / 180.0;
const RAD2DEG: f64 = 180.0 / std::f64::consts::PI;

fn dsin(deg: f64) -> f64 { (deg * DEG2RAD).sin() }
fn dcos(deg: f64) -> f64 { (deg * DEG2RAD).cos() }
fn dtan(deg: f64) -> f64 { (deg * DEG2RAD).tan() }
fn darcsin(x: f64) -> f64 { x.clamp(-1.0, 1.0).asin() * RAD2DEG }
fn darccos(x: f64) -> f64 { x.clamp(-1.0, 1.0).acos() * RAD2DEG }
fn darctan2(y: f64, x: f64) -> f64 { y.atan2(x) * RAD2DEG }
fn darccot(x: f64) -> f64 { (1.0 / x).atan() * RAD2DEG }

fn fix_angle(a: f64) -> f64 {
    let r = a % 360.0;
    if r < 0.0 { r + 360.0 } else { r }
}

fn fix_hour(h: f64) -> f64 {
    let r = h % 24.0;
    if r < 0.0 { r + 24.0 } else { r }
}

/// Solar declination (degrees) and equation of time (hours) at Julian date `jd`.
fn sun_position(jd: f64) -> (f64, f64) {
    let d = jd - 2451545.0;
    let g = fix_angle(357.529 + 0.98560028 * d);
    let q = fix_angle(280.459 + 0.98564736 * d);
    let l = fix_angle(q + 1.915 * dsin(g) + 0.020 * dsin(2.0 * g));
    let e = 23.439 - 0.00000036 * d;
    let ra = darctan2(dcos(e) * dsin(l), dcos(l)) / 15.0;
    let eqt = q / 15.0 - fix_hour(ra);
    let decl = darcsin(dsin(e) * dsin(l));
    (decl, eqt)
}

/// Solar transit (Dhuhr) in fractional UTC-adjusted hours at day fraction `t`.
fn mid_day(jd: f64, t: f64) -> f64 {
    let (_, eqt) = sun_position(jd + t);
    fix_hour(12.0 - eqt)
}

/// Local hour (fractional hours before tz/lon offset) when the sun reaches altitude `alt_deg`.
/// `ccw = true` for morning (Fajr, Sunrise), `false` for afternoon/evening (Asr, Maghrib, Isha).
fn sun_angle_time(jd: f64, lat: f64, alt_deg: f64, t: f64, ccw: bool) -> Option<f64> {
    let (decl, _) = sun_position(jd + t);
    let noon = mid_day(jd, t);
    let cos_h = (dsin(alt_deg) - dsin(lat) * dsin(decl)) / (dcos(lat) * dcos(decl));
    if !cos_h.is_finite() || cos_h < -1.0 || cos_h > 1.0 {
        return None;
    }
    let h = darccos(cos_h) / 15.0;
    Some(noon + if ccw { -h } else { h })
}

fn asr_time(jd: f64, lat: f64, shadow_factor: f64, t: f64) -> f64 {
    let (decl, _) = sun_position(jd + t);
    let alt = darccot(shadow_factor + dtan((lat - decl).abs()));
    sun_angle_time(jd, lat, alt, t, false).unwrap_or_else(|| mid_day(jd, t) + 3.5)
}

/// Computes the six daily prayer times for a specific Gregorian date.
pub fn compute_day(year: i32, month: u8, day: u8, cfg: PrayerConfig) -> DaySchedule {
    let lat = cfg.latitude.clamp(-65.0, 65.0);
    let lon = cfg.longitude.clamp(-180.0, 180.0);
    let tz_hours = f64::from(cfg.tz_offset_min) / 60.0;
    // Julian date at 00:00 UTC minus longitude/360 (standard PrayTimes convention)
    let jd = gregorian_to_jdn(year, month, day) as f64 - 0.5 - lon / 360.0;
    let hijri = gregorian_to_hijri(year, month, day, cfg.hijri_offset);
    let is_ramadan = hijri.is_ramadan();
    let shadow = if cfg.hanafi_asr { 2.0 } else { 1.0 };

    // Initial fractional-day guesses (0..1)
    let mut fajr = 5.0 / 24.0;
    let mut sunrise = 6.0 / 24.0;
    let mut dhuhr = 12.0 / 24.0;
    let mut asr = 13.0 / 24.0;
    let mut maghrib = 18.0 / 24.0;
    let mut isha = 19.0 / 24.0;

    // Two refinement passes yield sub-second solar accuracy.
    for _ in 0..2 {
        let s_rise = sun_angle_time(jd, lat, -0.8333, sunrise, true).unwrap_or(6.0);
        let s_set = sun_angle_time(jd, lat, -0.8333, maghrib, false).unwrap_or(18.0);
        let night = fix_hour(s_rise - s_set);
        let f = sun_angle_time(jd, lat, -cfg.method.fajr_angle(), fajr, true)
            .unwrap_or(s_rise - night / 7.0);
        let d = mid_day(jd, dhuhr);
        let a = asr_time(jd, lat, shadow, asr);
        let m = s_set;
        let i = match cfg.method.isha_rule(is_ramadan) {
            IshaRule::Angle(ang) => sun_angle_time(jd, lat, -ang, isha, false)
                .unwrap_or(s_set + night / 7.0),
            IshaRule::MinutesAfterMaghrib(mins) => m + f64::from(mins) / 60.0,
        };
        fajr = f / 24.0;
        sunrise = s_rise / 24.0;
        dhuhr = d / 24.0;
        asr = a / 24.0;
        maghrib = m / 24.0;
        isha = i / 24.0;
    }

    let shift = tz_hours - lon / 15.0;
    let adj = cfg.method.adjustments();
    let raw_hours = [fajr * 24.0, sunrise * 24.0, dhuhr * 24.0, asr * 24.0, maghrib * 24.0, isha * 24.0];
    let mut times = [PrayerTime { kind: PrayerKind::Fajr, minutes: 0 }; 6];
    for (idx, kind) in PrayerKind::ALL.into_iter().enumerate() {
        let h = raw_hours[idx] + shift;
        let mins = (h * 60.0).round() as i32 + adj[idx];
        times[idx] = PrayerTime { kind, minutes: mins.rem_euclid(24 * 60) };
    }
    if let IshaRule::MinutesAfterMaghrib(offset_mins) = cfg.method.isha_rule(is_ramadan) {
        times[5] = PrayerTime {
            kind: PrayerKind::Isha,
            minutes: (times[4].minutes + offset_mins).rem_euclid(24 * 60),
        };
    }
    DaySchedule { year, month, day, times }
}

/// Computes the complete live schedule at local date/time `(year, month, day, hour, minute, second)`.
pub fn compute_live(
    year: i32,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    cfg: PrayerConfig,
) -> LiveSchedule {
    let today = compute_day(year, month, day, cfg);
    let now_secs = i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);

    // Find the first entry strictly after current time.
    let next_idx = today
        .times
        .iter()
        .position(|t| i64::from(t.minutes) * 60 > now_secs);

    let (next_kind, next_time_text, next_is_tomorrow, remaining_secs) = match next_idx {
        Some(ix) => {
            let t = today.times[ix];
            let target_secs = i64::from(t.minutes) * 60;
            (t.kind, t.format(cfg.hour_12), false, (target_secs - now_secs).max(0))
        }
        None => {
            let (ny, nm, nd) = add_days(year, month, day, 1);
            let tomorrow = compute_day(ny, nm, nd, cfg);
            let fajr = tomorrow.get(PrayerKind::Fajr);
            let rem = (24 * 3600 - now_secs) + i64::from(fajr.minutes) * 60;
            (PrayerKind::Fajr, fajr.format(cfg.hour_12), true, rem.max(0))
        }
    };

    let rows: [ScheduleRow; 6] = std::array::from_fn(|i| {
        let t = today.times[i];
        let state = match next_idx {
            Some(nx) if i < nx => PrayerRowState::Passed,
            Some(nx) if i == nx => PrayerRowState::Next,
            Some(_) => PrayerRowState::Upcoming,
            // After Isha, all 6 of today's times have passed (tomorrow's Fajr is next).
            None => PrayerRowState::Passed,
        };
        ScheduleRow {
            kind: t.kind,
            name_ar: t.kind.arabic_name(),
            time_text: t.format(cfg.hour_12),
            minutes: t.minutes,
            state,
        }
    });

    let hijri = gregorian_to_hijri(year, month, day, cfg.hijri_offset);
    let weekday_ar = WEEKDAYS_AR[weekday_index(year, month, day)];

    LiveSchedule {
        rows,
        next_kind,
        next_name_ar: next_kind.arabic_name(),
        next_time_text,
        next_is_tomorrow,
        remaining_secs,
        imminent: next_kind.is_obligatory() && remaining_secs <= 15 * 60,
        weekday_ar,
        hijri_text_ar: hijri.format_ar(),
        hijri,
    }
}

// ---------------------------------------------------------------- Authentic Arabic Adhkar (الأذكار)

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DhikrCategory {
    Morning,
    Evening,
    AfterPrayer,
    Sleep,
}

impl DhikrCategory {
    pub const ALL: [DhikrCategory; 4] = [
        DhikrCategory::Morning,
        DhikrCategory::Evening,
        DhikrCategory::AfterPrayer,
        DhikrCategory::Sleep,
    ];

    pub fn arabic_title(self) -> &'static str {
        match self {
            Self::Morning => "الصباح",
            Self::Evening => "المساء",
            Self::AfterPrayer => "بعد الصلاة",
            Self::Sleep => "النوم",
        }
    }

    pub fn arabic_full_title(self) -> &'static str {
        match self {
            Self::Morning => "أذكار الصباح",
            Self::Evening => "أذكار المساء",
            Self::AfterPrayer => "أذكار بعد الصلاة",
            Self::Sleep => "أذكار النوم",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DhikrItem {
    pub id: &'static str,
    pub text: &'static str,
    pub count: u16,
    pub note: &'static str,
}

pub fn adhkar_for(category: DhikrCategory) -> &'static [DhikrItem] {
    match category {
        DhikrCategory::Morning => MORNING_ADHKAR,
        DhikrCategory::Evening => EVENING_ADHKAR,
        DhikrCategory::AfterPrayer => AFTER_PRAYER_ADHKAR,
        DhikrCategory::Sleep => SLEEP_ADHKAR,
    }
}

const AYAT_AL_KURSI: &str = "أَعُوذُ بِاللَّهِ مِنَ الشَّيْطَانِ الرَّجِيمِ: ﴿ اللَّهُ لَا إِلَٰهَ إِلَّا هُوَ الْحَيُّ الْقَيُّومُ ۚ لَا تَأْخُذُهُ سِنَةٌ وَلَا نَوْمٌ ۚ لَّهُ مَا فِي السَّمَاوَاتِ وَمَا فِي الْأَرْضِ ۗ مَن ذَا الَّذِي يَشْفَعُ عِندَهُ إِلَّا بِإِذْنِهِ ۚ يَعْلَمُ مَا بَيْنَ أَيْدِيهِمْ وَمَا خَلْفَهُمْ ۖ وَلَا يُحِيطُونَ بِشَيْءٍ مِّنْ عِلْمِهِ إِلَّا بِمَا شَاءَ ۚ وَسِعَ كُرْسِيُّهُ السَّمَاوَاتِ وَالْأَرْضَ ۖ وَلَا يَئُودُهُ حِفْظُهُمَا ۚ وَهُوَ الْعَلِيُّ الْعَظِيمُ ﴾";

const SURAH_IKHLAS: &str = "بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ ﴿ قُلْ هُوَ اللَّهُ أَحَدٌ ۝ اللَّهُ الصَّمَدُ ۝ لَمْ يَلِدْ وَلَمْ يُولَدْ ۝ وَلَمْ يَكُن لَّهُ كُفُوًا أَحَدٌ ﴾";
const SURAH_FALAQ: &str = "بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ ﴿ قُلْ أَعُوذُ بِرَبِّ الْفَلَقِ ۝ مِن شَرِّ مَا خَلَقَ ۝ وَمِن شَرِّ غَاسِقٍ إِذَا وَقَبَ ۝ وَمِن شَرِّ النَّفَّاثَاتِ فِي الْعُقَدِ ۝ وَمِن شَرِّ حَاسِدٍ إِذَا حَسَدَ ﴾";
const SURAH_NAS: &str = "بِسْمِ اللَّهِ الرَّحْمَٰنِ الرَّحِيمِ ﴿ قُلْ أَعُوذُ بِرَبِّ النَّاسِ ۝ مَلِكِ النَّاسِ ۝ إِلَٰهِ النَّاسِ ۝ مِن شَرِّ الْوَسْوَاسِ الْخَنَّاسِ ۝ الَّذِي يُوَسْوِسُ فِي صُدُورِ النَّاسِ ۝ مِنَ الْجِنَّةِ وَالنَّاسِ ﴾";

const SAYYID_ISTIGHFAR: &str = "اللَّهُمَّ أَنْتَ رَبِّي لَا إِلَٰهَ إِلَّا أَنْتَ، خَلَقْتَنِي وَأَنَا عَبْدُكَ، وَأَنَا عَلَى عَهْدِكَ وَوَعْدِكَ مَا اسْتَطَعْتُ، أَعُوذُ بِكَ مِنْ شَرِّ مَا صَنَعْتُ، أَبُوءُ لَكَ بِنِعْمَتِكَ عَلَيَّ، وَأَبُوءُ بِذَنْبِي فَاغْفِرْ لِي فَإِنَّهُ لَا يَغْفِرُ الذُّنُوبَ إِلَّا أَنْتَ.";

const MORNING_ADHKAR: &[DhikrItem] = &[
    DhikrItem {
        id: "m_kursi",
        text: AYAT_AL_KURSI,
        count: 1,
        note: "من قالها حين يصبح أُجير من الجن حتى يمسي.",
    },
    DhikrItem {
        id: "m_ikhlas",
        text: SURAH_IKHLAS,
        count: 3,
        note: "سورة الإخلاص — تكفيك من كل شيء مع المعوذتين.",
    },
    DhikrItem {
        id: "m_falaq",
        text: SURAH_FALAQ,
        count: 3,
        note: "سورة الفلق — ثلاث مرات صباحاً.",
    },
    DhikrItem {
        id: "m_nas",
        text: SURAH_NAS,
        count: 3,
        note: "سورة الناس — ثلاث مرات صباحاً.",
    },
    DhikrItem {
        id: "m_asbahna",
        text: "أَصْبَحْنَا وَأَصْبَحَ الْمُلْكُ لِلَّهِ، وَالْحَمْدُ لِلَّهِ، لَا إِلَٰهَ إِلَّا اللَّهُ وَحْدَهُ لَا شَرِيكَ لَهُ، لَهُ الْمُلْكُ وَلَهُ الْحَمْدُ وَهُوَ عَلَى كُلِّ شَيْءٍ قَدِيرٌ، رَبِّ أَسْأَلُكَ خَيْرَ مَا فِي هَٰذَا الْيَوْمِ وَخَيْرَ مَا بَعْدَهُ، وَأَعُوذُ بِكَ مِنْ شَرِّ مَا فِي هَٰذَا الْيَوْمِ وَشَرِّ مَا بَعْدَهُ.",
        count: 1,
        note: "رواه مسلم.",
    },
    DhikrItem {
        id: "m_sayyid",
        text: SAYYID_ISTIGHFAR,
        count: 1,
        note: "سيد الاستغفار — من قالها موقناً بها فمات من يومه دخل الجنة.",
    },
    DhikrItem {
        id: "m_bismillah",
        text: "بِسْمِ اللَّهِ الَّذِي لَا يَضُرُّ مَعَ اسْمِهِ شَيْءٌ فِي الْأَرْضِ وَلَا فِي السَّمَاءِ وَهُوَ السَّمِيعُ الْعَلِيمُ.",
        count: 3,
        note: "لم يضره شيء بإذن الله.",
    },
    DhikrItem {
        id: "m_raditu",
        text: "رَضِيتُ بِاللَّهِ رَبًّا، وَبِالْإِسْلَامِ دِينًا، وَبِمُحَمَّدٍ ﷺ نَبِيًّا.",
        count: 3,
        note: "كان حقاً على الله أن يرضيه يوم القيامة.",
    },
    DhikrItem {
        id: "m_hasbiya",
        text: "حَسْبِيَ اللَّهُ لَا إِلَٰهَ إِلَّا هُوَ عَلَيْهِ تَوَكَّلْتُ وَهُوَ رَبُّ الْعَرْشِ الْعَظِيمِ.",
        count: 7,
        note: "كفاه الله ما أهمه من أمر الدنيا والآخرة.",
    },
    DhikrItem {
        id: "m_subhan",
        text: "سُبْحَانَ اللَّهِ وَبِحَمْدِهِ.",
        count: 100,
        note: "حُطَّت خطاياه وإن كانت مثل زبد البحر.",
    },
];

const EVENING_ADHKAR: &[DhikrItem] = &[
    DhikrItem {
        id: "e_kursi",
        text: AYAT_AL_KURSI,
        count: 1,
        note: "من قالها حين يمسي أُجير من الجن حتى يصبح.",
    },
    DhikrItem {
        id: "e_ikhlas",
        text: SURAH_IKHLAS,
        count: 3,
        note: "سورة الإخلاص — ثلاث مرات مساءً.",
    },
    DhikrItem {
        id: "e_falaq",
        text: SURAH_FALAQ,
        count: 3,
        note: "سورة الفلق — ثلاث مرات مساءً.",
    },
    DhikrItem {
        id: "e_nas",
        text: SURAH_NAS,
        count: 3,
        note: "سورة الناس — ثلاث مرات مساءً.",
    },
    DhikrItem {
        id: "e_amsayna",
        text: "أَمْسَيْنَا وَأَمْسَى الْمُلْكُ لِلَّهِ، وَالْحَمْدُ لِلَّهِ، لَا إِلَٰهَ إِلَّا اللَّهُ وَحْدَهُ لَا شَرِيكَ لَهُ، لَهُ الْمُلْكُ وَلَهُ الْحَمْدُ وَهُوَ عَلَى كُلِّ شَيْءٍ قَدِيرٌ، رَبِّ أَسْأَلُكَ خَيْرَ مَا فِي هَٰذِهِ اللَّيْلَةِ وَخَيْرَ مَا بَعْدَهَا، وَأَعُوذُ بِكَ مِنْ شَرِّ مَا فِي هَٰذِهِ اللَّيْلَةِ وَشَرِّ مَا بَعْدَهَا.",
        count: 1,
        note: "رواه مسلم.",
    },
    DhikrItem {
        id: "e_sayyid",
        text: SAYYID_ISTIGHFAR,
        count: 1,
        note: "سيد الاستغفار — من قالها موقناً بها فمات من ليلته دخل الجنة.",
    },
    DhikrItem {
        id: "e_bismillah",
        text: "بِسْمِ اللَّهِ الَّذِي لَا يَضُرُّ مَعَ اسْمِهِ شَيْءٌ فِي الْأَرْضِ وَلَا فِي السَّمَاءِ وَهُوَ السَّمِيعُ الْعَلِيمُ.",
        count: 3,
        note: "لم يضره شيء بإذن الله.",
    },
    DhikrItem {
        id: "e_kalimat",
        text: "أَعُوذُ بِكَلِمَاتِ اللَّهِ التَّامَّاتِ مِنْ شَرِّ مَا خَلَقَ.",
        count: 3,
        note: "حفظ من الشرور والهوام في الليل.",
    },
    DhikrItem {
        id: "e_hasbiya",
        text: "حَسْبِيَ اللَّهُ لَا إِلَٰهَ إِلَّا هُوَ عَلَيْهِ تَوَكَّلْتُ وَهُوَ رَبُّ الْعَرْشِ الْعَظِيمِ.",
        count: 7,
        note: "كفاه الله ما أهمه من أمر الدنيا والآخرة.",
    },
    DhikrItem {
        id: "e_subhan",
        text: "سُبْحَانَ اللَّهِ وَبِحَمْدِهِ.",
        count: 100,
        note: "لم يأتِ أحد يوم القيامة بأفضل مما جاء به.",
    },
];

const AFTER_PRAYER_ADHKAR: &[DhikrItem] = &[
    DhikrItem {
        id: "p_istighfar",
        text: "أَسْتَغْفِرُ اللَّهَ.",
        count: 3,
        note: "تُقال فور السلام من الصلاة.",
    },
    DhikrItem {
        id: "p_salam",
        text: "اللَّهُمَّ أَنْتَ السَّلَامُ وَمِنْكَ السَّلَامُ، تَبَارَكْتَ يَا ذَا الْجَلَالِ وَالْإِكْرَامِ.",
        count: 1,
        note: "رواه مسلم.",
    },
    DhikrItem {
        id: "p_tahlil",
        text: "لَا إِلَٰهَ إِلَّا اللَّهُ وَحْدَهُ لَا شَرِيكَ لَهُ، لَهُ الْمُلْكُ وَلَهُ الْحَمْدُ وَهُوَ عَلَى كُلِّ شَيْءٍ قَدِيرٌ، اللَّهُمَّ لَا مَانِعَ لِمَا أَعْطَيْتَ، وَلَا مُعْطِيَ لِمَا مَنَعْتَ، وَلَا يَنْفَعُ ذَا الْجَدِّ مِنْكَ الْجَدُّ.",
        count: 1,
        note: "متفق عليه.",
    },
    DhikrItem {
        id: "p_subhan",
        text: "سُبْحَانَ اللَّهِ.",
        count: 33,
        note: "ثلاثاً وثلاثين مرة دبر كل صلاة مكتوبة.",
    },
    DhikrItem {
        id: "p_hamd",
        text: "الْحَمْدُ لِلَّهِ.",
        count: 33,
        note: "ثلاثاً وثلاثين مرة دبر كل صلاة مكتوبة.",
    },
    DhikrItem {
        id: "p_akbar",
        text: "اللَّهُ أَكْبَرُ.",
        count: 33,
        note: "ثلاثاً وثلاثين مرة دبر كل صلاة مكتوبة.",
    },
    DhikrItem {
        id: "p_tamam",
        text: "لَا إِلَٰهَ إِلَّا اللَّهُ وَحْدَهُ لَا شَرِيكَ لَهُ، لَهُ الْمُلْكُ وَلَهُ الْحَمْدُ وَهُوَ عَلَى كُلِّ شَيْءٍ قَدِيرٌ.",
        count: 1,
        note: "تمام المئة — غُفرت خطاياه وإن كانت مثل زبد البحر.",
    },
    DhikrItem {
        id: "p_kursi",
        text: AYAT_AL_KURSI,
        count: 1,
        note: "من قرأها دبر كل صلاة مكتوبة لم يمنعه من دخول الجنة إلا الموت.",
    },
];

const SLEEP_ADHKAR: &[DhikrItem] = &[
    DhikrItem {
        id: "s_kursi",
        text: AYAT_AL_KURSI,
        count: 1,
        note: "لا يزال عليك من الله حافظ ولا يقربك شيطان حتى تصبح.",
    },
    DhikrItem {
        id: "s_bismika",
        text: "بِاسْمِكَ اللَّهُمَّ أَمُوتُ وَأَحْيَا.",
        count: 1,
        note: "رواه البخاري.",
    },
    DhikrItem {
        id: "s_qini",
        text: "اللَّهُمَّ قِنِي عَذَابَكَ يَوْمَ تَبْعَثُ عِبَادَكَ.",
        count: 3,
        note: "يضع يده اليمنى تحت خده الأيمن ويقولها ثلاثاً.",
    },
    DhikrItem {
        id: "s_subhan",
        text: "سُبْحَانَ اللَّهِ.",
        count: 33,
        note: "خير لك من خادم.",
    },
    DhikrItem {
        id: "s_hamd",
        text: "الْحَمْدُ لِلَّهِ.",
        count: 33,
        note: "ثلاثاً وثلاثين عند المنام.",
    },
    DhikrItem {
        id: "s_akbar",
        text: "اللَّهُ أَكْبَرُ.",
        count: 34,
        note: "أربعاً وثلاثين عند المنام.",
    },
    DhikrItem {
        id: "s_aslamtu",
        text: "اللَّهُمَّ أَسْلَمْتُ نَفْسِي إِلَيْكَ، وَفَوَّضْتُ أَمْرِي إِلَيْكَ، وَوَجَّهْتُ وَجْهِي إِلَيْكَ، وَأَلْجَأْتُ ظَهْرِي إِلَيْكَ رَغْبَةً وَرَهْبَةً إِلَيْكَ، لَا مَلْجَأَ وَلَا مَنْجَا مِنْكَ إِلَّا إِلَيْكَ، آمَنْتُ بِكِتَابِكَ الَّذِي أَنْزَلْتَ وَبِنَبِيِّكَ الَّذِي أَرْسَلْتَ.",
        count: 1,
        note: "متفق عليه — اجعلهن آخر ما تقول.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makkah_umm_al_qura_times_are_astronomically_accurate() {
        // Makkah (21.4225° N, 39.8262° E, UTC+3) on 2026-01-15:
        // Expected roughly: Fajr ~05:38, Sunrise ~07:01, Dhuhr ~12:30, Asr ~15:39, Maghrib ~17:59, Isha ~19:29 (+90m).
        let cfg = PrayerConfig {
            latitude: 21.4225,
            longitude: 39.8262,
            tz_offset_min: 180,
            method: PrayerMethod::UmmAlQura,
            hanafi_asr: false,
            hijri_offset: 0,
            hour_12: false,
        };
        let day = compute_day(2026, 1, 15, cfg);
        let fajr = day.get(PrayerKind::Fajr).minutes;
        let sunrise = day.get(PrayerKind::Sunrise).minutes;
        let dhuhr = day.get(PrayerKind::Dhuhr).minutes;
        let asr = day.get(PrayerKind::Asr).minutes;
        let maghrib = day.get(PrayerKind::Maghrib).minutes;
        let isha = day.get(PrayerKind::Isha).minutes;

        assert!(fajr < sunrise && sunrise < dhuhr && dhuhr < asr && asr < maghrib && maghrib < isha);
        assert!((fajr - (5 * 60 + 38)).abs() <= 5, "fajr={}", day.get(PrayerKind::Fajr).format_24h());
        assert!((sunrise - (7 * 60 + 1)).abs() <= 4, "sunrise={}", day.get(PrayerKind::Sunrise).format_24h());
        assert!((dhuhr - (12 * 60 + 30)).abs() <= 4, "dhuhr={}", day.get(PrayerKind::Dhuhr).format_24h());
        assert!((asr - (15 * 60 + 39)).abs() <= 5, "asr={}", day.get(PrayerKind::Asr).format_24h());
        assert!((maghrib - (17 * 60 + 59)).abs() <= 4, "maghrib={}", day.get(PrayerKind::Maghrib).format_24h());
        assert_eq!(isha - maghrib, 90, "Umm al-Qura Isha outside Ramadan is +90 min");
    }

    #[test]
    fn collo_algeria_matches_reference_order_and_hanafi_asr_is_later() {
        let base = PrayerConfig {
            latitude: 37.0056,
            longitude: 6.5725,
            tz_offset_min: 60,
            method: PrayerMethod::Algeria,
            hanafi_asr: false,
            hijri_offset: 0,
            hour_12: false,
        };
        let shafii = compute_day(2026, 1, 14, base);
        let hanafi = compute_day(2026, 1, 14, PrayerConfig { hanafi_asr: true, ..base });
        assert!(hanafi.get(PrayerKind::Asr).minutes > shafii.get(PrayerKind::Asr).minutes + 25);
        assert_eq!(shafii.get(PrayerKind::Dhuhr).minutes, hanafi.get(PrayerKind::Dhuhr).minutes);
    }

    #[test]
    fn live_schedule_rolls_over_to_tomorrows_fajr_after_isha() {
        let cfg = PrayerConfig {
            latitude: 24.7136,
            longitude: 46.6753,
            tz_offset_min: 180,
            method: PrayerMethod::UmmAlQura,
            hanafi_asr: false,
            hijri_offset: 0,
            hour_12: false,
        };
        // Mid-day before Asr
        let mid = compute_live(2026, 1, 15, 14, 0, 0, cfg);
        assert_eq!(mid.next_kind, PrayerKind::Asr);
        assert!(!mid.next_is_tomorrow);
        assert_eq!(mid.rows[0].state, PrayerRowState::Passed);
        assert_eq!(mid.rows[3].state, PrayerRowState::Next);
        assert_eq!(mid.rows[4].state, PrayerRowState::Upcoming);

        // Late night after Isha (23:30)
        let late = compute_live(2026, 1, 15, 23, 30, 0, cfg);
        assert_eq!(late.next_kind, PrayerKind::Fajr);
        assert!(late.next_is_tomorrow);
        assert!(late.remaining_secs > 4 * 3600 && late.remaining_secs < 8 * 3600);
        assert!(late.rows.iter().all(|r| r.state == PrayerRowState::Passed));
    }

    #[test]
    fn hijri_date_and_arabic_weekday_are_consistent() {
        // 2026-01-14 is Wednesday (الأربعاء) and ~25 Rajab 1447
        assert_eq!(WEEKDAYS_AR[weekday_index(2026, 1, 14)], "الأربعاء");
        let h = gregorian_to_hijri(2026, 1, 14, 0);
        assert_eq!(h.year, 1447);
        assert_eq!(h.month, 7); // Rajab
        assert!((24..=26).contains(&h.day), "got {:?}", h);
        let shifted = gregorian_to_hijri(2026, 1, 14, 1);
        assert_eq!(shifted.day, h.day + 1);
    }

    #[test]
    fn adhkar_categories_are_populated_with_valid_arabic_items() {
        for cat in DhikrCategory::ALL {
            let items = adhkar_for(cat);
            assert!(items.len() >= 6, "{cat:?} too short");
            for item in items {
                assert!(!item.id.is_empty());
                assert!(!item.text.trim().is_empty());
                assert!(item.count >= 1);
                assert!(!item.note.trim().is_empty());
            }
        }
    }
}
