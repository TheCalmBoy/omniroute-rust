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
        if !is_known_timezone(zone) {
            return Err(format!("unknown time zone '{zone}'"));
        }
        if let Some(mode) = self.mode.as_deref() {
            if mode != "allow_only" {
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
                if !COMBO_SCHEDULE_DAYS.contains(&day.as_str()) {
                    return Err(format!("window {n} has an unknown day '{}'", day));
                }
            }
            if !is_clock_time(&window.start) {
                return Err(format!("window {n} start must be HH:mm"));
            }
            if window.end != "24:00" && !is_clock_time(&window.end) {
                return Err(format!("window {n} end must be HH:mm"));
            }
            if window.start == window.end {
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
                (has(today) && clock.time >= window.start) || (has(yesterday) && clock.time < window.end)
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
    let offset = utc_offset_seconds(zone, now_unix)?;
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
    /// `(unix seconds when it takes effect, offset seconds)`, ascending.
    transitions: Vec<(i64, i32)>,
    /// Offset used before the first transition.
    initial: i32,
}

impl ZoneData {
    fn offset_at(&self, now_unix: i64) -> i32 {
        match self.transitions.binary_search_by(|(at, _)| at.cmp(&now_unix)) {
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
    let block_len = |(isut, isstd, leap, timecnt, typecnt, charcnt): (usize, usize, usize, usize, usize, usize), width: usize| {
        timecnt * width + timecnt + typecnt * 6 + charcnt + leap * (width + 4) + isstd + isut
    };
    let v1 = header(0)?;
    if version < b'2' {
        return parse_block(bytes, 44, v1, 4);
    }
    // Skip the v1 block, then the repeated header, then read the 64-bit block.
    let v2_header_at = 44 + block_len(v1, 4);
    let v2 = header(v2_header_at)?;
    parse_block(bytes, v2_header_at + 44, v2, 8)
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
