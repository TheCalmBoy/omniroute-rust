//! Time-window target schedules.
//!
//! Mirrors `open-sse/services/combo/targetSchedule.ts@v3.8.55`: a step may
//! declare the local wall-clock windows in which it is eligible, in a named IANA
//! zone. `endpointCapabilities.ts@v3.8.55:164-168` drops every step whose
//! schedule does not match the current instant, and a combo left with no active
//! step answers 503 `combo_schedule_inactive` (`:231-236`).
//!
//! The fork has no `chrono-tz` (it is not in the offline registry cache), so the
//! zone offset is read straight from the system TZif database: `/usr/share/zoneinfo`
//! is the same data `Intl.DateTimeFormat` consults upstream, and the parser below
//! is the smallest thing that answers "what is the UTC offset in this zone at
//! this instant".

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};

/// `COMBO_SCHEDULE_DAYS` — Sunday first, as upstream.
pub const COMBO_SCHEDULE_DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
/// `MAX_COMBO_SCHEDULE_WINDOWS`.
pub const MAX_COMBO_SCHEDULE_WINDOWS: usize = 32;
/// Longest accepted zone name (`targetSchedule.ts:33`).
pub const MAX_TIMEZONE_LEN: usize = 80;

/// One active window. `start`/`end` are `HH:mm`; `end` may be `"24:00"`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScheduleWindow {
    #[serde(default)]
    pub days: Vec<String>,
    #[serde(default)]
    pub start: String,
    #[serde(default)]
    pub end: String,
}

/// A step's active hours. `mode` is only ever `"allow_only"` upstream.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TargetSchedule {
    #[serde(default)]
    pub timezone: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default)]
    pub windows: Vec<ScheduleWindow>,
}

impl TargetSchedule {
    /// Canonical stored form: trimmed/case-corrected zone, mode,
    /// days and clock times (`" asia/tehran "`, `"mon"` store as
    /// `Asia/Tehran`, `Mon`).
    pub fn normalize(&mut self) {
        if let Some(zone) = canonical_timezone(&self.timezone) {
            self.timezone = zone;
        } else {
            self.timezone = self.timezone.trim().to_string();
        }
        if let Some(mode) = self.mode.as_mut() {
            *mode = mode.trim().to_ascii_lowercase();
        }
        for window in &mut self.windows {
            window.start = window.start.trim().to_string();
            window.end = window.end.trim().to_string();
            for day in &mut window.days {
                let trimmed = day.trim();
                if let Some(canonical) = COMBO_SCHEDULE_DAYS
                    .iter()
                    .find(|known| known.eq_ignore_ascii_case(trimmed))
                {
                    *day = canonical.to_string();
                } else {
                    *day = trimmed.to_string();
                }
            }
        }
    }

    /// Schema-validate against `comboTargetScheduleSchema@v3.8.55`.
    pub fn validate(&self) -> Result<(), String> {
        let zone = self.timezone.trim();
        if zone.is_empty() {
            return Err("active hours need a time zone".to_string());
        }
        if zone.chars().count() > MAX_TIMEZONE_LEN {
            return Err(format!(
                "time zone is longer than {MAX_TIMEZONE_LEN} characters"
            ));
        }
        if canonical_timezone(zone).is_none() {
            return Err(format!("unknown time zone '{zone}'"));
        }
        if let Some(mode) = self.mode.as_deref() {
            if !mode.trim().eq_ignore_ascii_case("allow_only") {
                return Err("schedule mode must be 'allow_only'".to_string());
            }
        }
        if self.windows.is_empty() {
            return Err("active hours need at least one window".to_string());
        }
        if self.windows.len() > MAX_COMBO_SCHEDULE_WINDOWS {
            return Err(format!(
                "active hours accept at most {MAX_COMBO_SCHEDULE_WINDOWS} windows"
            ));
        }
        for (index, window) in self.windows.iter().enumerate() {
            let n = index + 1;
            if window.days.is_empty() {
                return Err(format!("window {n} has no days"));
            }
            if window.days.len() > COMBO_SCHEDULE_DAYS.len() {
                return Err(format!("window {n} has too many days"));
            }
            for day in &window.days {
                if !COMBO_SCHEDULE_DAYS
                    .iter()
                    .any(|known| known.eq_ignore_ascii_case(day.trim()))
                {
                    return Err(format!("window {n} has an unknown day '{}'", day));
                }
            }
            if !is_clock_time(window.start.trim()) {
                return Err(format!("window {n} start must be HH:mm"));
            }
            if window.end.trim() != "24:00" && !is_clock_time(window.end.trim()) {
                return Err(format!("window {n} end must be HH:mm"));
            }
            if window.start.trim() == window.end.trim() {
                return Err(format!("window {n} end must differ from start"));
            }
        }
        Ok(())
    }

    /// Wall clock in the schedule's zone at `now_unix`.
    pub fn local_clock(&self, now_unix: i64) -> Option<LocalClock> {
        local_clock(&self.timezone, now_unix)
    }

    /// Is this step eligible at `now_unix`? A schedule that cannot be evaluated
    /// is inactive: upstream returns `false` from the matcher too
    /// (`targetSchedule.ts:100`).
    pub fn is_active_at(&self, now_unix: i64) -> bool {
        let Some(clock) = self.local_clock(now_unix) else {
            return false;
        };
        self.is_active_in(&clock)
    }

    /// Pure window test against an already-resolved wall clock.
    pub fn is_active_in(&self, clock: &LocalClock) -> bool {
        let today = COMBO_SCHEDULE_DAYS[clock.day];
        let yesterday = COMBO_SCHEDULE_DAYS[(clock.day + 6) % 7];
        self.windows.iter().any(|window| {
            let has = |day: &str| window.days.iter().any(|d| d == day);
            if window.start < window.end {
                has(today) && clock.time >= window.start && clock.time < window.end
            } else {
                // An overnight window belongs to the day it starts on.
                (has(today) && clock.time >= window.start)
                    || (has(yesterday) && clock.time < window.end)
            }
        })
    }
}

/// One instant seen from one zone: weekday index (0 = Sunday) and `HH:mm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalClock {
    pub day: usize,
    pub time: String,
}

fn is_clock_time(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 5
        && bytes[2] == b':'
        && bytes[0].is_ascii_digit()
        && bytes[1].is_ascii_digit()
        && bytes[3].is_ascii_digit()
        && bytes[4].is_ascii_digit()
        && (0..24).contains(&((bytes[0] - b'0') * 10 + (bytes[1] - b'0')))
        && (0..60).contains(&((bytes[3] - b'0') * 10 + (bytes[4] - b'0')))
}

/// Canonical zone name for operator input: trimmed, case-insensitive
/// match against the zoneinfo database, `utc`/`gmt`/`z` aliases.
pub fn canonical_timezone(zone: &str) -> Option<String> {
    let trimmed = zone.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.starts_with('/')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
    {
        return None;
    }
    if matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "utc" | "gmt" | "z" | "etc/utc" | "etc/gmt" | "universal" | "zulu"
    ) {
        return Some("UTC".to_string());
    }
    if is_known_timezone(trimmed) {
        return Some(trimmed.to_string());
    }
    // Case-insensitive scan of zone names (bounded depth).
    fn scan(dir: &std::path::Path, prefix: &str, depth: usize, want: &str) -> Option<String> {
        if depth > 3 {
            return None;
        }
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let relative = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            if relative.eq_ignore_ascii_case(want) && entry.path().is_file() {
                return Some(relative);
            }
            if entry.path().is_dir() {
                if let Some(found) = scan(&entry.path(), &relative, depth + 1, want) {
                    return Some(found);
                }
            }
        }
        None
    }
    for root in zone_roots() {
        if let Some(found) = scan(&root, "", 0, trimmed) {
            if is_known_timezone(&found) {
                return Some(found);
            }
        }
    }
    None
}

/// `UTC` and system zone names are accepted only when the database can answer.
pub fn is_known_timezone(zone: &str) -> bool {
    if zone.is_empty() || zone.contains("..") || zone.starts_with('/') {
        return false;
    }
    if !zone
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
    {
        return false;
    }
    zone_data(zone).is_some()
}

/// Seconds since the Unix epoch, the instant a schedule is evaluated against.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Wall clock in `zone` at `now_unix`, or `None` when the zone is unavailable.
pub fn local_clock(zone: &str, now_unix: i64) -> Option<LocalClock> {
    let canonical = canonical_timezone(zone)?;
    let offset = utc_offset_seconds(&canonical, now_unix)?;
    let local = now_unix.checked_add(offset as i64)?;
    // 1970-01-01 was a Thursday, index 4 with Sunday first.
    let days = local.div_euclid(86_400);
    let day = (days + 4).rem_euclid(7) as usize;
    let secs = local.rem_euclid(86_400);
    Some(LocalClock {
        day,
        time: format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60),
    })
}

/// UTC offset in seconds for `zone` at `now_unix`.
pub fn utc_offset_seconds(zone: &str, now_unix: i64) -> Option<i32> {
    let data = zone_data(zone)?;
    Some(data.offset_at(now_unix))
}

/// Parsed TZif database entry: transition instants and their UTC offsets.
struct ZoneData {
    transitions: Vec<(i64, i32)>,
    initial: i32,
    /// POSIX TZ footer rule for instants past the last transition
    /// (many zones stop listing transitions around 2037; without the
    /// footer the final offset froze forever).
    footer: Option<PosixRule>,
}

#[derive(Clone, Copy)]
struct PosixRule {
    std_offset: i32,
    dst_offset: Option<i32>,
    start: Option<(u32, u32, u32, i64)>, // (month, week, weekday, secs)
    end: Option<(u32, u32, u32, i64)>,
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = ((month + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_year(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    yoe + era * 400
        + if doe - (365 * yoe + yoe / 4 - yoe / 100) >= 306 {
            1
        } else {
            0
        }
}

impl PosixRule {
    fn transition_unix(&self, year: i64, rule: (u32, u32, u32, i64), offset_before: i32) -> i64 {
        let (month, week, weekday, secs) = rule;
        let first = days_from_civil(year, month, 1);
        let first_weekday = (first + 4).rem_euclid(7) as u32;
        let mut day = 1 + (weekday + 7 - first_weekday) % 7 + (week - 1) * 7;
        // Week 5 = last occurrence.
        let next_month = if month == 12 {
            days_from_civil(year + 1, 1, 1)
        } else {
            days_from_civil(year, month + 1, 1)
        };
        while days_from_civil(year, month, day) >= next_month {
            day -= 7;
        }
        days_from_civil(year, month, day) * 86_400 + secs - offset_before as i64
    }

    fn offset_at(&self, now_unix: i64) -> i32 {
        let (Some(dst), Some(start), Some(end)) = (self.dst_offset, self.start, self.end) else {
            return self.std_offset;
        };
        let year = civil_year(now_unix.div_euclid(86_400));
        for y in [year - 1, year, year + 1] {
            let start_unix = self.transition_unix(y, start, self.std_offset);
            let end_unix = self.transition_unix(y, end, dst);
            if start_unix < end_unix {
                if now_unix >= start_unix && now_unix < end_unix {
                    return dst;
                }
            } else if now_unix >= start_unix || now_unix < end_unix {
                return dst;
            }
        }
        self.std_offset
    }
}

fn parse_posix_offset(text: &str) -> Option<(i32, usize)> {
    let bytes = text.as_bytes();
    let mut i = 0;
    let sign = match bytes.first() {
        Some(b'-') => {
            i = 1;
            1
        }
        Some(b'+') => {
            i = 1;
            -1
        }
        _ => -1,
    };
    let start = i;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b':') {
        i += 1;
    }
    if i == start {
        return None;
    }
    let mut parts = text[start..i].split(':');
    let hours: i32 = parts.next()?.parse().ok()?;
    let minutes: i32 = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    let seconds: i32 = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    Some((sign * (hours * 3600 + minutes * 60 + seconds), i))
}

fn parse_posix_name(text: &str) -> Option<usize> {
    if text.starts_with('<') {
        return text.find('>').map(|end| end + 1);
    }
    let len = text
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .map(|c| c.len_utf8())
        .sum::<usize>();
    (len >= 3).then_some(len)
}

fn parse_posix_rule_day(text: &str) -> Option<((u32, u32, u32, i64), usize)> {
    let (day_part, rest) = match text.split_once('/') {
        Some((day, time)) => (day, Some(time)),
        None => (text, None),
    };
    let secs = match rest {
        Some(time) => {
            let (offset, _) = parse_posix_offset(time)?;
            -offset as i64
        }
        None => 2 * 3600,
    };
    if let Some(m) = day_part.strip_prefix('M') {
        let mut parts = m.split('.');
        let month: u32 = parts.next()?.parse().ok()?;
        let week: u32 = parts.next()?.parse().ok()?;
        let weekday: u32 = parts.next()?.parse().ok()?;
        if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
            return None;
        }
        Some(((month, week, weekday, secs), text.len()))
    } else {
        // Julian forms: approximate with month/week of that day in a
        // non-leap year (rare in modern footers).
        let n: u32 = day_part.trim_start_matches('J').parse().ok()?;
        let month = (n / 30).min(11) + 1;
        Some(((month, 1, 0, secs), text.len()))
    }
}

fn parse_posix_footer(text: &str) -> Option<PosixRule> {
    let text = text.trim();
    let name_len = parse_posix_name(text)?;
    let (std_offset, used) = parse_posix_offset(&text[name_len..])?;
    let rest = &text[name_len + used..];
    if rest.is_empty() {
        return Some(PosixRule {
            std_offset,
            dst_offset: None,
            start: None,
            end: None,
        });
    }
    let dst_name_len = parse_posix_name(rest)?;
    let after_name = &rest[dst_name_len..];
    let (dst_offset, used) = if after_name.starts_with(',') {
        (std_offset + 3600, 0)
    } else {
        parse_posix_offset(after_name)?
    };
    let rules = after_name[used..].strip_prefix(',')?;
    let (start_text, end_text) = rules.split_once(',')?;
    let (start, _) = parse_posix_rule_day(start_text)?;
    let (end, _) = parse_posix_rule_day(end_text)?;
    Some(PosixRule {
        std_offset,
        dst_offset: Some(dst_offset),
        start: Some(start),
        end: Some(end),
    })
}

impl ZoneData {
    fn offset_at(&self, now_unix: i64) -> i32 {
        if let Some((last_at, _)) = self.transitions.last() {
            if now_unix > *last_at {
                if let Some(footer) = &self.footer {
                    return footer.offset_at(now_unix);
                }
            }
        }
        match self
            .transitions
            .binary_search_by(|(at, _)| at.cmp(&now_unix))
        {
            Ok(index) => self.transitions[index].1,
            Err(0) => self.initial,
            Err(index) => self.transitions[index - 1].1,
        }
    }
}

fn zone_cache() -> &'static Mutex<HashMap<String, Option<&'static ZoneData>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Option<&'static ZoneData>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Cap on cached zones. Entries are leaked `ZoneData` (the `&'static`
/// is the point), and the key is operator-supplied text, misses
/// included -- uncapped, every distinct typo'd zone name in a schedule
/// was retained for the life of the process. Real installs name a
/// handful of zones; past the cap the cache clears and re-reads.
const MAX_CACHED_ZONES: usize = 64;

fn zone_data(zone: &str) -> Option<&'static ZoneData> {
    if let Ok(cache) = zone_cache().lock() {
        if let Some(hit) = cache.get(zone) {
            return *hit;
        }
    }
    let parsed = read_zone(zone).map(|data| &*Box::leak(Box::new(data)));
    if let Ok(mut cache) = zone_cache().lock() {
        if cache.len() >= MAX_CACHED_ZONES && !cache.contains_key(zone) {
            cache.clear();
        }
        cache.insert(zone.to_string(), parsed);
    }
    parsed
}

fn zone_roots() -> Vec<std::path::PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("TZDIR") {
        roots.push(std::path::PathBuf::from(dir));
    }
    roots.push(std::path::PathBuf::from("/usr/share/zoneinfo"));
    roots.push(std::path::PathBuf::from("/usr/lib/zoneinfo"));
    roots.push(std::path::PathBuf::from("/etc/zoneinfo"));
    roots
}

fn read_zone(zone: &str) -> Option<ZoneData> {
    for root in zone_roots() {
        let path = root.join(zone);
        if let Ok(bytes) = std::fs::read(&path) {
            if let Some(data) = parse_tzif(&bytes) {
                return Some(data);
            }
        }
    }
    None
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let slice = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn be64(bytes: &[u8], at: usize) -> Option<i64> {
    let slice = bytes.get(at..at + 8)?;
    Some(i64::from_be_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

/// Parse a TZif file (RFC 8536). The 64-bit (v2+) block is preferred; a v1-only
/// file falls back to its 32-bit block.
fn parse_tzif(bytes: &[u8]) -> Option<ZoneData> {
    if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
        return None;
    }
    let version = bytes[4];
    let header = |at: usize| -> Option<(usize, usize, usize, usize, usize, usize)> {
        Some((
            be32(bytes, at + 20)? as usize, // isutcnt
            be32(bytes, at + 24)? as usize, // isstdcnt
            be32(bytes, at + 28)? as usize, // leapcnt
            be32(bytes, at + 32)? as usize, // timecnt
            be32(bytes, at + 36)? as usize, // typecnt
            be32(bytes, at + 40)? as usize, // charcnt
        ))
    };
    let block_len = |(isut, isstd, leap, timecnt, typecnt, charcnt): (
        usize,
        usize,
        usize,
        usize,
        usize,
        usize,
    ),
                     width: usize| {
        timecnt * width + timecnt + typecnt * 6 + charcnt + leap * (width + 4) + isstd + isut
    };
    let v1 = header(0)?;
    if version < b'2' {
        return parse_block(bytes, 44, v1, 4);
    }
    // Skip the v1 block, then the repeated header, then read the 64-bit block.
    let v2_header_at = 44 + block_len(v1, 4);
    let v2 = header(v2_header_at)?;
    let mut data = parse_block(bytes, v2_header_at + 44, v2, 8)?;
    let footer_at = v2_header_at + 44 + block_len(v2, 8);
    if let Some(footer) = bytes.get(footer_at..) {
        if let Ok(text) = std::str::from_utf8(footer) {
            data.footer = parse_posix_footer(text.trim_matches('\n'));
        }
    }
    Some(data)
}

fn parse_block(
    bytes: &[u8],
    at: usize,
    (isut, isstd, leap, timecnt, typecnt, charcnt): (usize, usize, usize, usize, usize, usize),
    width: usize,
) -> Option<ZoneData> {
    if typecnt == 0 || charcnt == 0 && typecnt == 0 {
        return None;
    }
    let mut cursor = at;
    let mut times: Vec<i64> = Vec::with_capacity(timecnt);
    for _ in 0..timecnt {
        let value = if width == 8 {
            be64(bytes, cursor)?
        } else {
            be32(bytes, cursor)? as i32 as i64
        };
        times.push(value);
        cursor += width;
    }
    let indices = bytes.get(cursor..cursor + timecnt)?.to_vec();
    cursor += timecnt;
    let mut offsets: Vec<i32> = Vec::with_capacity(typecnt);
    let mut is_dst: Vec<bool> = Vec::with_capacity(typecnt);
    for _ in 0..typecnt {
        let utoff = be32(bytes, cursor)? as i32;
        let dst = *bytes.get(cursor + 4)? != 0;
        offsets.push(utoff);
        is_dst.push(dst);
        cursor += 6;
    }
    let _ = (charcnt, isut, isstd, leap);
    if offsets.is_empty() {
        return None;
    }
    let transitions: Vec<(i64, i32)> = times
        .iter()
        .zip(indices.iter())
        .filter_map(|(at, index)| offsets.get(*index as usize).map(|off| (*at, *off)))
        .collect();
    // Before the first transition the offset is the first non-DST type, which is
    // what a v1-only file means and what `localtime` does.
    let initial = is_dst
        .iter()
        .position(|dst| !dst)
        .and_then(|index| offsets.get(index).copied())
        .unwrap_or(offsets[0]);
    let mut transitions = transitions;
    transitions.sort_by_key(|(at, _)| *at);
    Some(ZoneData {
        transitions,
        initial,
        footer: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(days: &[&str], start: &str, end: &str) -> ScheduleWindow {
        ScheduleWindow {
            days: days.iter().map(|d| d.to_string()).collect(),
            start: start.to_string(),
            end: end.to_string(),
        }
    }

    #[test]
    fn a_window_is_validated_like_the_upstream_schema() {
        let ok = TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![window(&["Mon", "Tue"], "09:00", "17:00")],
        };
        assert!(ok.validate().is_ok(), "{:?}", ok.validate());

        let mut bad = ok.clone();
        bad.timezone = "Mars/Olympus".to_string();
        assert!(bad.validate().is_err());

        let mut overnight = ok.clone();
        overnight.windows = vec![window(&["Fri"], "22:00", "24:00")];
        assert!(overnight.validate().is_ok());

        let mut same = ok.clone();
        same.windows = vec![window(&["Fri"], "09:00", "09:00")];
        assert!(same.validate().is_err());

        let mut nested = ok.clone();
        nested.timezone = "../../etc/passwd".to_string();
        assert!(nested.validate().is_err());

        let mut empty = ok.clone();
        empty.windows = Vec::new();
        assert!(empty.validate().is_err());
    }

    #[test]
    fn timezone_canonicalises_and_footer_rules_apply() {
        assert_eq!(canonical_timezone(" utc ").as_deref(), Some("UTC"));
        assert_eq!(
            canonical_timezone("asia/tehran").as_deref(),
            Some("Asia/Tehran")
        );
        let mut schedule = TargetSchedule {
            timezone: " asia/tehran ".to_string(),
            mode: Some(" ALLOW_ONLY ".to_string()),
            windows: vec![window(&["mon"], " 09:00 ", "17:00")],
        };
        schedule.normalize();
        assert_eq!(schedule.timezone, "Asia/Tehran");
        assert_eq!(schedule.windows[0].days, vec!["Mon".to_string()]);
        assert!(schedule.validate().is_ok());
        // EST5EDT footer: July 2045 is DST (-4h), January is -5h.
        let rule = parse_posix_footer("EST5EDT,M3.2.0,M11.1.0").unwrap();
        let july_2045 = days_from_civil(2045, 7, 1) * 86_400;
        let jan_2045 = days_from_civil(2045, 1, 15) * 86_400;
        assert_eq!(rule.offset_at(july_2045), -4 * 3600);
        assert_eq!(rule.offset_at(jan_2045), -5 * 3600);
        let fixed = parse_posix_footer("<+03>-3").unwrap();
        assert_eq!(fixed.offset_at(july_2045), 3 * 3600);
    }

    #[test]
    fn active_hours_match_a_wall_clock() {
        // 2026-12-10 is a Thursday. 12:00 UTC.
        let now = 1_796_904_000i64;
        let clock = local_clock("UTC", now).expect("UTC must resolve");
        assert_eq!(COMBO_SCHEDULE_DAYS[clock.day], "Thu");

        let daytime = TargetSchedule {
            timezone: "UTC".to_string(),
            mode: Some("allow_only".to_string()),
            windows: vec![window(&["Thu"], "09:00", "17:00")],
        };
        assert!(daytime.is_active_at(now));
        assert!(!daytime.is_active_at(now + 6 * 3600));

        // An overnight window belongs to the day it starts on: 23:30 Thursday
        // and 01:00 Friday are both inside "Thu 22:00-02:00".
        let overnight = TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![window(&["Thu"], "22:00", "02:00")],
        };
        assert!(overnight.is_active_at(now + 11 * 3600 + 1800));
        assert!(overnight.is_active_at(now + 13 * 3600));
        assert!(!overnight.is_active_at(now + 15 * 3600));
    }

    #[test]
    fn a_named_zone_shifts_the_wall_clock() {
        // Asia/Tehran is UTC+03:30 with no DST: 12:00 UTC is 15:30 local.
        let now = 1_796_904_000i64;
        let Some(clock) = local_clock("Asia/Tehran", now) else {
            return; // zone database absent on this host
        };
        assert_eq!(clock.time, "15:30");
    }
}
