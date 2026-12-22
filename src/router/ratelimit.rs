//! Smart 429 handling: authoritative signals, interval quota estimation,
//! per-key+model cooldowns, and pacing/selection.
//!
//! Design (owner-approved 2026-12-17): all key usage goes through this
//! gateway, so observed per-key window usage is ground truth and quota
//! bounds are hard constraints, not guesses.
//!
//! 1. **Authoritative signals first.** `Retry-After`, `x-ratelimit-*`
//!    limit/remaining/reset headers (OpenAI/Anthropic/Groq spellings), and
//!    Gemini's quota metric + `retryDelay` body name the dimension and the
//!    reset instant. The key+model cools until then; siblings keep serving.
//! 2. **Interval estimation, pooled across keys.** Per provider+model
//!    (keys assumed same tier; user-configured limits always win) each
//!    dimension keeps `[lower, upper]`: a success at window usage `u`
//!    proves `limit >= u`; an attributed 429 at usage `u` proves
//!    `limit <= u`. Many keys narrow the interval far faster than one.
//!    An unattributed 429 tightens only the most saturated dimension that
//!    cannot be exonerated (usage below its proven lower bound exonerates
//!    a dimension), preferring minute-scale windows, and is recorded at
//!    lower attribution confidence. Contradictions (tier change, shared
//!    org bucket) reset that one dimension — no elaborate decay, since
//!    usage outside the gateway is out of scope by design.
//! 3. **Pacing/selection (Pedro's per-window policy, 2026-12-19).**
//!    Per-second/per-minute windows are NOT squeezed: when an interval
//!    is tight, dispatch is paced smoothly at a conservative fraction
//!    of the proven lower bound. Hourly/daily/weekly/monthly windows
//!    ARE squeezed until the provider 429s — no pacing block, only
//!    headroom scoring steers selection. Estimates never raise a
//!    user limit.
//! 4. **Adaptive cooldown fallback** when the provider says nothing:
//!    escalating per key+model, decaying on success, half-open single
//!    probe after expiry.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE_NAME: &str = "learned-rate-limits.json";
const MAX_MODELS: usize = 512;
const MAX_COOLDOWNS: usize = 4096;
const MAX_USAGE_KEYS: usize = 4096;
const MAX_EVENTS_PER_KEY: usize = 20_000;
const USAGE_RETENTION_MS: u64 = 32 * 86_400_000;
/// Bounds older than this are widened once on access (tier may have moved).
const STALE_BOUND_MS: u64 = 30 * 86_400_000;
const PROBE_CLAIM_MS: u64 = 30_000;
const SAVE_THROTTLE_MS: u64 = crate::SAVE_THROTTLE_MS;
/// Adaptive fallback ladder when no authoritative reset is given.
const ADAPTIVE_STEPS_MS: [u64; 6] = [10_000, 30_000, 60_000, 180_000, 600_000, 1_200_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Dimension {
    Rps,
    Tps,
    Rpm,
    Tpm,
    Rph,
    Tph,
    Rpd,
    Tpd,
    Rpw,
    Tpw,
    RpMonth,
    TpMonth,
}

impl Dimension {
    pub fn all() -> [Dimension; 12] {
        use Dimension::*;
        [Rps, Tps, Rpm, Tpm, Rph, Tph, Rpd, Tpd, Rpw, Tpw, RpMonth, TpMonth]
    }
    pub fn name(self) -> &'static str {
        use Dimension::*;
        match self {
            Rps => "rps",
            Tps => "tps",
            Rpm => "rpm",
            Tpm => "tpm",
            Rph => "rph",
            Tph => "tph",
            Rpd => "rpd",
            Tpd => "tpd",
            Rpw => "rpw",
            Tpw => "tpw",
            RpMonth => "rpMonth",
            TpMonth => "tpMonth",
        }
    }
    pub fn window_ms(self) -> u64 {
        use Dimension::*;
        match self {
            Rps | Tps => 1_000,
            Rpm | Tpm => 60_000,
            Rph | Tph => 3_600_000,
            Rpd | Tpd => 86_400_000,
            Rpw | Tpw => 604_800_000,
            RpMonth | TpMonth => 30 * 86_400_000,
        }
    }
    /// Pedro's per-window margin policy: short windows (second/minute)
    /// pace smoothly; hour-and-longer windows squeeze until 429.
    pub fn paced(self) -> bool {
        self.window_ms() <= 60_000
    }
    pub fn is_tokens(self) -> bool {
        use Dimension::*;
        matches!(self, Tps | Tpm | Tph | Tpd | Tpw | TpMonth)
    }
    /// Prior weight for unattributed-429 attribution: providers overwhelmingly
    /// rate-limit on minute windows first, then day, then hour/second.
    fn attribution_prior(self) -> f64 {
        use Dimension::*;
        match self {
            Rpm => 1.0,
            Tpm => 0.95,
            Rpd => 0.7,
            Tpd => 0.65,
            Rph => 0.5,
            Tph => 0.45,
            Rps => 0.4,
            Tps => 0.35,
            Rpw => 0.3,
            Tpw => 0.25,
            RpMonth => 0.2,
            TpMonth => 0.15,
        }
    }
    pub fn from_name(name: &str) -> Option<Dimension> {
        Dimension::all().into_iter().find(|d| d.name() == name)
    }
}

/// What the provider itself told us about a 429 (or a success's headroom).
/// One header bucket (requests/tokens x window). All buckets are
/// kept: learning only the binding one ignored the token limit.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BucketSignal {
    pub dimension: Option<Dimension>,
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    pub reset_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RateLimitSignal {
    #[serde(default)]
    pub buckets: Vec<BucketSignal>,
    pub retry_after_ms: Option<u64>,
    pub reset_at_ms: Option<u64>,
    pub dimension: Option<Dimension>,
    pub limit: Option<u64>,
    pub remaining: Option<u64>,
    /// Which spelling produced this ("retry-after", "x-ratelimit",
    /// "anthropic-ratelimit", "gemini-body", ...).
    pub source: String,
}

impl RateLimitSignal {
    pub fn is_empty(&self) -> bool {
        self.retry_after_ms.is_none()
            && self.reset_at_ms.is_none()
            && self.dimension.is_none()
            && self.limit.is_none()
            && self.buckets.is_empty()
    }
    /// Absolute instant the key may be tried again, if stated.
    pub fn cooldown_until_ms(&self, now_ms: u64) -> Option<u64> {
        let from_retry = self.retry_after_ms.map(|ms| now_ms.saturating_add(ms));
        let until = match (from_retry, self.reset_at_ms) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        // Belt and braces: no signal bans longer than a month.
        until.map(|u| u.min(now_ms.saturating_add(31 * 86_400_000)))
    }

    /// Cooldown expiry capped at the stated bucket's own window: a
    /// minute bucket claiming a reset/Retry-After an hour out is a
    /// lying or broken header and must not brick the account for
    /// 15min+ (the old `window.max(900s)` cap did exactly that),
    /// while a daily bucket's stated day-long wait is honoured in
    /// full. With no stated dimension the anti-brick cap is 900s.
    pub fn capped_cooldown_until_ms(&self, now_ms: u64) -> Option<u64> {
        let until = self.cooldown_until_ms(now_ms)?;
        let cap_ms = self
            .buckets
            .iter()
            .find(|b| b.remaining == Some(0))
            .and_then(|b| b.dimension)
            .or(self.dimension)
            .map(|dim| dim.window_ms())
            .unwrap_or(900_000);
        Some(until.min(now_ms.saturating_add(cap_ms)))
    }
}

fn parse_u64(value: &str) -> Option<u64> {
    // `inf` parsed to u64::MAX and pinned a learned limit forever.
    value
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1e12)
        .map(|v| v as u64)
}

/// Parse a duration spelling: bare seconds, `1m30s`, `6m0s`, `1.5s`, `500ms`.
fn parse_duration_ms(value: &str) -> Option<u64> {
    let v = value.trim().to_ascii_lowercase();
    if let Ok(secs) = v.parse::<f64>() {
        return (secs.is_finite() && secs >= 0.0)
            .then_some(((secs * 1000.0) as u64).min(31 * 86_400_000));
    }
    let mut total = 0f64;
    let mut num = String::new();
    let mut chars = v.chars().peekable();
    let mut any = false;
    while let Some(c) = chars.next() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let n: f64 = num.parse().ok()?;
        num.clear();
        let mult = match c {
            'd' => 86_400_000.0,
            'w' => 604_800_000.0,
            'h' => 3_600_000.0,
            'm' => {
                if chars.peek() == Some(&'s') {
                    chars.next();
                    1.0
                } else {
                    60_000.0
                }
            }
            's' => 1_000.0,
            _ => return None,
        };
        total += n * mult;
        any = true;
    }
    if !num.is_empty() || !any || !total.is_finite() {
        return None;
    }
    Some((total as u64).min(31 * 86_400_000))
}

/// Days from civil date (Howard Hinnant's algorithm, inverse of the
/// `civil_from_days` used for formatting elsewhere in the crate).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    crate::time::days_from_civil(y, m, d)
}

/// Parse an IMF-fixdate HTTP-date (`Wed, 21 Oct 2015 07:28:00 GMT`) to epoch ms.
fn parse_http_date_ms(value: &str) -> Option<u64> {
    let mut parts = value.trim().split_whitespace();
    let _weekday = parts.next()?;
    let day: u32 = parts.next()?.parse().ok()?;
    let month = match parts.next()? {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts.next()?.parse().ok()?;
    let mut time = parts.next()?.split(':');
    let h: i64 = time.next()?.parse().ok()?;
    let min: i64 = time.next()?.parse().ok()?;
    let sec: i64 = time.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + h * 3600 + min * 60 + sec;
    (secs >= 0).then_some(secs as u64 * 1000)
}

/// Parse `Retry-After`: delta-seconds or HTTP-date.
pub fn parse_retry_after(value: &str, now_ms: u64) -> Option<u64> {
    let v = value.trim();
    if let Ok(secs) = v.parse::<u64>() {
        return Some(secs.min(86_400) * 1000);
    }
    let at = parse_http_date_ms(v)?;
    Some(at.saturating_sub(now_ms).min(86_400_000))
}

/// Parse a reset header value: epoch seconds/ms, ISO-8601, or duration.
fn parse_reset_ms(value: &str, now_ms: u64) -> Option<u64> {
    // A reset further out than a month is a broken header, not a
    // quota window: clamp so inf/huge epochs cannot ban an
    // account+model forever across restarts.
    const MAX_RESET_AHEAD_MS: u64 = 31 * 86_400_000;
    let clamp = |until: u64| until.min(now_ms.saturating_add(MAX_RESET_AHEAD_MS));
    let v = value.trim();
    if let Ok(n) = v.parse::<f64>() {
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        if n > 1e12 {
            return Some(clamp(n as u64)); // epoch ms
        }
        if n > 1e9 {
            return Some(clamp((n * 1000.0) as u64)); // epoch s
        }
        return Some(clamp(now_ms.saturating_add((n * 1000.0) as u64))); // seconds from now
    }
    if let Some(ms) = parse_iso8601_ms(v) {
        return Some(clamp(ms));
    }
    parse_duration_ms(v).map(|d| clamp(now_ms.saturating_add(d)))
}

/// Minimal ISO-8601 `YYYY-MM-DDTHH:MM:SS(.fff)?(Z|±HH:MM)?` parser.
fn parse_iso8601_ms(value: &str) -> Option<u64> {
    let (date, time) = value.split_once('T')?;
    let mut d = date.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (time, offset_secs) = if let Some(t) = time.strip_suffix(['Z', 'z']) {
        (t, 0i64)
    } else if let Some(idx) = time.rfind(['+', '-']) {
        let (t, off) = time.split_at(idx);
        let sign = if time.as_bytes()[idx] == b'+' { 1 } else { -1 };
        let mut o = off[1..].split(':');
        let oh: i64 = o.next()?.parse().ok()?;
        let om: i64 = o.next().unwrap_or("0").parse().ok()?;
        (t, sign * (oh * 3600 + om * 60))
    } else {
        (time, 0)
    };
    let mut t = time.split(':');
    let h: i64 = t.next()?.parse().ok()?;
    let min: i64 = t.next()?.parse().ok()?;
    let sec: f64 = t.next()?.parse().ok()?;
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + h * 3600 + min * 60 - offset_secs;
    let ms = secs * 1000 + (sec * 1000.0) as i64;
    (ms >= 0).then_some(ms as u64)
}

/// Extract every authoritative signal from response headers + error body.
///
/// Header spellings covered:
/// * `retry-after` (seconds or HTTP-date)
/// * OpenAI/Groq: `x-ratelimit-limit-requests`, `-remaining-requests`,
///   `-reset-requests`, and the `-tokens` twins (reset as duration `6m0s`)
/// * Anthropic: `anthropic-ratelimit-requests-limit/-remaining/-reset`
///   (reset as ISO-8601), `anthropic-ratelimit-tokens-*`,
///   `anthropic-ratelimit-input-tokens-*`
/// * generic `x-ratelimit-limit/-remaining/-reset`
///
/// Body spellings: Gemini `error.details[]` with `quotaMetric` /
/// `quotaId` and `retryDelay: "37s"`, plus the flat
/// `Quota exceeded for metric: ..._per_day, limit: 10` message.
pub fn parse_signal<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
    body: Option<&Value>,
    body_text: &str,
    now_ms: u64,
) -> RateLimitSignal {
    let mut signal = RateLimitSignal::default();
    // (dimension, limit, remaining, reset_at)
    let mut buckets: Vec<(Dimension, Option<u64>, Option<u64>, Option<u64>)> = Vec::new();
    let bucket = |dim: Dimension,
                      limit: Option<u64>,
                      remaining: Option<u64>,
                      reset: Option<u64>,
                      buckets: &mut Vec<(Dimension, Option<u64>, Option<u64>, Option<u64>)>| {
        if let Some(entry) = buckets.iter_mut().find(|(d, ..)| *d == dim) {
            entry.1 = entry.1.or(limit);
            entry.2 = entry.2.or(remaining);
            entry.3 = entry.3.or(reset);
        } else {
            buckets.push((dim, limit, remaining, reset));
        }
    };
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        let value = value.trim();
        if name == "retry-after" {
            if let Some(ms) = parse_retry_after(value, now_ms) {
                signal.retry_after_ms = Some(ms);
                signal.source = "retry-after".into();
            }
            continue;
        }
        // Normalise the three families to (kind, field) where kind is
        // requests/tokens and field is limit/remaining/reset.
        // (kind, field, source); kind may carry a window suffix
        // (requests-day, tokens-hour, rpd, tpm, ...).
        let parsed: Option<(&str, &str, &str)> = if let Some(rest) = name.strip_prefix("x-ratelimit-") {
            match rest.split_once('-') {
                Some((field, kind)) if matches!(field, "limit" | "remaining" | "reset") => {
                    Some((kind, field, "x-ratelimit"))
                }
                _ if matches!(rest, "limit" | "remaining" | "reset") => {
                    Some(("requests", rest, "x-ratelimit"))
                }
                _ => None,
            }
        } else if let Some(rest) = name.strip_prefix("anthropic-ratelimit-") {
            match rest.rsplit_once('-') {
                Some((kind, field)) if matches!(field, "limit" | "remaining" | "reset") => {
                    Some((kind, field, "anthropic-ratelimit"))
                }
                _ => None,
            }
        } else {
            None
        };
        let Some((kind, field, source)) = parsed else { continue };
        // Anthropic input-/output-tokens are separate buckets with
        // separate limits; folding either into total TPM pins a
        // wrong ceiling. Only plain tokens/requests map to a dim.
        let dim = dimension_for_kind(kind);
        let Some(dim) = dim else { continue };
        match field {
            "limit" => bucket(dim, parse_u64(value), None, None, &mut buckets),
            "remaining" => bucket(dim, None, parse_u64(value), None, &mut buckets),
            "reset" => bucket(dim, None, None, parse_reset_ms(value, now_ms), &mut buckets),
            _ => {}
        }
        if signal.source.is_empty() {
            signal.source = source.into();
        }
    }
    signal.buckets = buckets
        .iter()
        .map(|(dim, limit, remaining, reset)| BucketSignal {
            dimension: Some(*dim),
            limit: *limit,
            remaining: *remaining,
            reset_at_ms: *reset,
        })
        .collect();
    // The binding bucket is the one with nothing remaining; failing that,
    // the one with the least remaining fraction. Its dimension/limit/reset
    // become the signal's.
    buckets.sort_by_key(|(_, limit, remaining, _)| {
        let remaining = remaining.unwrap_or(u64::MAX);
        let limit = limit.unwrap_or(1).max(1);
        (remaining.saturating_mul(1000) / limit, remaining)
    });
    if let Some((dim, limit, remaining, reset)) = buckets.into_iter().next() {
        if remaining == Some(0) || signal.dimension.is_none() {
            signal.dimension = Some(dim);
            signal.limit = limit;
            signal.remaining = remaining;
            // The stated reset is honoured even when remaining was not
            // decremented to 0: a truthful 429 whose bucket still
            // claims headroom must cool until its reset (3s), not the
            // 120s circuit default.
            signal.reset_at_ms = signal.reset_at_ms.or(reset);
        }
    }
    parse_body_signal(body, body_text, &mut signal);
    signal
}

fn dimension_for_kind(kind: &str) -> Option<Dimension> {
    use Dimension::*;
    let k = kind.to_ascii_lowercase();
    if k.starts_with("input") || k.starts_with("output") {
        return None;
    }
    let tokens = k.contains("token") || k.starts_with('t');
    let dim = if k.contains("month") || k.ends_with("pmonth") {
        if tokens { TpMonth } else { RpMonth }
    } else if k.contains("week") || k.ends_with("pw") {
        if tokens { Tpw } else { Rpw }
    } else if k.contains("day") || k.contains("daily") || k.ends_with("pd") {
        if tokens { Tpd } else { Rpd }
    } else if k.contains("hour") || k.ends_with("ph") {
        if tokens { Tph } else { Rph }
    } else if k.contains("second") || k.ends_with("ps") {
        if tokens { Tps } else { Rps }
    } else if k.contains("request") || k.contains("token") || k.ends_with("pm") {
        if tokens { Tpm } else { Rpm }
    } else {
        return None;
    };
    Some(dim)
}

fn gemini_dimension(metric: &str) -> Option<Dimension> {
    let m = metric.to_ascii_lowercase();
    let tokens = m.contains("token");
    if m.contains("per_day") || m.contains("per day") || m.contains("daily") {
        Some(if tokens { Dimension::Tpd } else { Dimension::Rpd })
    } else if m.contains("per_minute") || m.contains("per minute") || m.contains("_requests") || tokens {
        Some(if tokens { Dimension::Tpm } else { Dimension::Rpm })
    } else {
        None
    }
}

fn parse_body_signal(body: Option<&Value>, body_text: &str, signal: &mut RateLimitSignal) {
    // Structured Gemini details: quotaMetric/quotaId + retryDelay.
    if let Some(body) = body {
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            match node {
                Value::Object(map) => {
                    for (key, value) in map {
                        match key.as_str() {
                            "quotaMetric" | "quotaId" | "quota_metric" => {
                                if let Some(metric) = value.as_str() {
                                    if signal.dimension.is_none() {
                                        signal.dimension = gemini_dimension(metric);
                                        if signal.dimension.is_some() {
                                            signal.source = "gemini-body".into();
                                        }
                                    }
                                }
                            }
                            "retryDelay" | "retry_delay" => {
                                if let Some(delay) = value.as_str() {
                                    if signal.retry_after_ms.is_none() {
                                        signal.retry_after_ms = parse_duration_ms(delay);
                                    }
                                } else if let Some(secs) = value.as_f64() {
                                    if signal.retry_after_ms.is_none() {
                                        if secs.is_finite() && secs >= 0.0 {
                                            signal.retry_after_ms =
                                                Some(((secs * 1000.0) as u64).min(900_000));
                                        }
                                    }
                                }
                            }
                            "quotaLimit" | "quota_limit" => {
                                if signal.limit.is_none() {
                                    signal.limit = value.as_u64().or_else(|| {
                                        value.as_str().and_then(parse_u64)
                                    });
                                }
                            }
                            _ => {}
                        }
                        stack.push(value);
                    }
                }
                Value::Array(items) => stack.extend(items.iter()),
                _ => {}
            }
        }
    }
    // Flat Gemini message: "Quota exceeded for metric: <metric>, limit: 10".
    let lower = body_text.to_ascii_lowercase();
    if lower.contains("quota exceeded for metric:") {
        if signal.dimension.is_none() {
            signal.dimension = gemini_dimension(&lower);
            if signal.dimension.is_some() {
                signal.source = "gemini-body".into();
            }
        }
        if signal.limit.is_none() {
            if let Some(idx) = lower.rfind("limit:") {
                let tail = &lower[idx + "limit:".len()..];
                let digits: String = tail
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                signal.limit = digits.parse().ok();
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Interval estimator + cooldowns + usage observation
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Interval {
    pub lower: u64,
    pub upper: Option<u64>,
    /// Observations that moved (or confirmed) a bound.
    pub samples: u64,
    /// 429s attributed to this dimension by the provider itself.
    pub attributed_429s: u64,
    /// 429s attributed by saturation heuristic (lower confidence).
    pub heuristic_429s: u64,
    pub contradictions: u64,
    pub updated_at_ms: u64,
}

impl Interval {
    /// 0..=1: sample depth discounted by interval width. A proven-exact
    /// interval (upper == lower) with samples approaches 1.
    pub fn confidence(&self) -> f64 {
        if self.samples == 0 {
            return 0.0;
        }
        let depth = (self.samples as f64 / (self.samples as f64 + 5.0)).min(0.95);
        let width_factor = match self.upper {
            None => 0.4,
            Some(upper) if upper <= self.lower => 1.0,
            Some(upper) => {
                let ratio = upper as f64 / self.lower.max(1) as f64;
                (1.0 / ratio.sqrt()).clamp(0.2, 1.0)
            }
        };
        (depth * width_factor).clamp(0.0, 1.0)
    }
    fn tight(&self) -> bool {
        match self.upper {
            Some(upper) => self.lower > 0 && upper as f64 <= self.lower as f64 * 1.25,
            None => false,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ModelEstimate {
    dims: HashMap<Dimension, Interval>,
    successes: u64,
    rate_limited: u64,
    last_429_at_ms: Option<u64>,
    last_429_dimension: Option<Dimension>,
    last_429_source: Option<String>,
    #[serde(default)]
    gateway_pacing_blocks: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Cooldown {
    until_ms: u64,
    #[serde(default)]
    set_at_ms: u64,
    /// Adaptive ladder position (0 = first refusal).
    level: usize,
    /// Half-open probe claim expiry: after `until_ms`, exactly one caller
    /// may probe; others keep skipping until the probe resolves or this
    /// claim lapses.
    probe_until_ms: u64,
    reason: String,
    /// Stated by the provider (Retry-After / reset / remaining=0),
    /// not inferred by the adaptive ladder. Drives the honest
    /// `blockedByEstimate` flag instead of a hardcoded true.
    #[serde(default)]
    authoritative: bool,
}

#[derive(Clone, Copy)]
struct UsageEvent {
    at_ms: u64,
    tokens: u64,
    /// Requests this entry represents: 1 live, more after a restart
    /// restores an aggregated bucket.
    count: u64,
    /// Cumulative count/tokens including this event, over the key's
    /// whole retained deque history. Window sums become a binary
    /// search + prefix difference instead of an O(events) scan per
    /// success (20k cap: 5-6x p50, 2.8x CPU, R27-G G1). Absolute, not
    /// deque-relative, so front-pruning never invalidates them.
    cum_count: u64,
    cum_tokens: u64,
}

/// Persisted usage bucket: events aggregated at a resolution that coarsens
/// with age (1s under 2m, 1m under 2h, 1h beyond), so a month of history
/// per key is ~800 buckets worst case, not one row per request. `at_ms`
/// is the bucket's last instant, so restored usage lingers at most one
/// resolution step past its window — conservative for pacing, never early.
#[derive(Clone, Copy, Serialize, Deserialize)]
struct UsageBucket {
    at_ms: u64,
    count: u64,
    tokens: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Persisted {
    estimates: HashMap<String, ModelEstimate>,
    cooldowns: HashMap<String, Cooldown>,
    /// Per key+model aggregated usage, so pacing/estimation are not blind
    /// for the first window after a restart. Absent in older files.
    #[serde(default)]
    usage: HashMap<String, Vec<UsageBucket>>,
}

#[derive(Default)]
struct Inner {
    estimates: HashMap<(String, String), ModelEstimate>,
    cooldowns: HashMap<(String, String, String), Cooldown>,
    usage: HashMap<(String, String, String), VecDeque<UsageEvent>>,
    last_used_ms: HashMap<(String, String, String), u64>,
    /// Per-key usage snapshot cache for selection: (second bucket, event
    /// count, usage). Pacing/selection tolerates 1s staleness; learning
    /// paths always snapshot exactly.
    snapshot_cache: HashMap<(String, String, String), (u64, usize, HashMap<Dimension, u64>)>,
    last_save_ms: u64,
    dirty: bool,
    save_seq: u64,
}

/// Cloneable handle (Arc inside via Mutex state shared by reference in
/// AppState; constructed once at boot).
pub struct SmartRateLimiter {
    inner: Mutex<Inner>,
    path: Option<PathBuf>,
    /// Highest snapshot sequence durably written (see `finish_save`).
    written_seq: Mutex<u64>,
}

impl Default for SmartRateLimiter {
    fn default() -> Self {
        Self::new(None)
    }
}

fn model_key(provider: &str, model: &str) -> String {
    format!("{provider}\u{1f}{model}")
}
fn cooldown_key(provider: &str, model: &str, account: &str) -> String {
    format!("{provider}\u{1f}{model}\u{1f}{account}")
}

/// Aggregate live events into persisted buckets (see [`UsageBucket`]).
fn aggregate_usage(events: &VecDeque<UsageEvent>, now_ms: u64) -> Vec<UsageBucket> {
    let mut out: Vec<UsageBucket> = Vec::new();
    for event in events {
        let age = now_ms.saturating_sub(event.at_ms);
        if age > USAGE_RETENTION_MS {
            continue;
        }
        let resolution = if age < 120_000 {
            1_000
        } else if age < 7_200_000 {
            60_000
        } else {
            3_600_000
        };
        let bucket_at = (event.at_ms / resolution + 1) * resolution - 1;
        match out.last_mut() {
            Some(last) if last.at_ms == bucket_at => {
                last.count = last.count.saturating_add(event.count);
                last.tokens = last.tokens.saturating_add(event.tokens);
            }
            _ => out.push(UsageBucket {
                at_ms: bucket_at.min(now_ms.max(event.at_ms)),
                count: event.count,
                tokens: event.tokens,
            }),
        }
    }
    out
}

/// Restore persisted usage buckets as aggregated events. Expired buckets
/// are dropped; future-dated ones (clock skew / moved clock) are clamped
/// when within a minute, discarded beyond that, so a bad clock cannot
/// pin a key as saturated for a month.
fn restore_usage(inner: &mut Inner, usage: HashMap<String, Vec<UsageBucket>>, now_ms: u64) {
    for (key, buckets) in usage.into_iter().take(MAX_USAGE_KEYS) {
        let mut parts = key.split('\u{1f}');
        let (Some(p), Some(m), Some(a)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let key = (p.to_string(), m.to_string(), a.to_string());
        let mut events: VecDeque<UsageEvent> = buckets
            .into_iter()
            .filter_map(|bucket| {
                if bucket.count == 0 || bucket.at_ms <= now_ms.saturating_sub(USAGE_RETENTION_MS) {
                    return None;
                }
                let at_ms = if bucket.at_ms > now_ms {
                    if bucket.at_ms - now_ms > 60_000 {
                        return None;
                    }
                    now_ms
                } else {
                    bucket.at_ms
                };
                Some(UsageEvent {
                    at_ms,
                    tokens: bucket.tokens,
                    count: bucket.count,
                    cum_count: 0,
                    cum_tokens: 0,
                })
            })
            .collect();
        events.make_contiguous().sort_by_key(|e| e.at_ms);
        let (mut cum_count, mut cum_tokens) = (0u64, 0u64);
        for event in events.iter_mut() {
            cum_count = cum_count.saturating_add(event.count);
            cum_tokens = cum_tokens.saturating_add(event.tokens);
            event.cum_count = cum_count;
            event.cum_tokens = cum_tokens;
        }
        if let Some(last) = events.back() {
            inner.last_used_ms.insert(key.clone(), last.at_ms);
        }
        if !events.is_empty() {
            inner.usage.insert(key, events);
        }
    }
}

impl SmartRateLimiter {
    pub fn new(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join(FILE_NAME));
        let mut inner = Inner::default();
        if let Some(path) = &path {
            if let Ok(text) = std::fs::read_to_string(path) {
                match serde_json::from_str::<Persisted>(&text) {
                    Ok(persisted) => {
                    let now = crate::router::quota::now_ms();
                    for (key, mut estimate) in persisted.estimates {
                        // Persisted learned state is untrusted input:
                        // a hand-edited/corrupt-but-parseable file must
                        // not ban forever (u64::MAX until, rpm:0).
                        estimate.dims.retain(|_, interval| {
                            interval.lower = interval.lower.min(1_000_000_000_000);
                            interval.upper = interval
                                .upper
                                .map(|u| u.min(1_000_000_000_000))
                                .filter(|u| *u > 0 && *u >= interval.lower);
                            interval.samples = interval.samples.min(1_000_000);
                            !(interval.lower == 0 && interval.upper == Some(0))
                        });
                        if let Some((provider, model)) = key.split_once('\u{1f}') {
                            inner
                                .estimates
                                .insert((provider.to_string(), model.to_string()), estimate);
                        }
                    }
                    for (key, mut cooldown) in persisted.cooldowns {
                        cooldown.until_ms =
                            cooldown.until_ms.min(now.saturating_add(31 * 86_400_000));
                        cooldown.level = cooldown.level.min(ADAPTIVE_STEPS_MS.len() - 1);
                        let mut parts = key.split('\u{1f}');
                        if let (Some(p), Some(m), Some(a)) =
                            (parts.next(), parts.next(), parts.next())
                        {
                            inner.cooldowns.insert(
                                (p.to_string(), m.to_string(), a.to_string()),
                                cooldown,
                            );
                        }
                    }
                    restore_usage(&mut inner, persisted.usage, crate::router::quota::now_ms());
                    }
                    Err(error) => {
                        // Fail open (fresh estimates beat a gateway that
                        // will not start) but keep the evidence.
                        let quarantine = path.with_extension(format!(
                            "json.corrupt-{}",
                            crate::router::quota::now_ms()
                        ));
                        let _ = std::fs::rename(path, &quarantine);
                        tracing::warn!(
                            %error,
                            quarantined = %quarantine.display(),
                            "learned rate-limit state corrupt; quarantined, starting fresh"
                        );
                    }
                }
            }
        }
        Self { inner: Mutex::new(inner), path, written_seq: Mutex::new(0) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Persist estimates+cooldowns+aggregated usage atomically (tmp +
    /// rename), throttled to one write per SAVE_THROTTLE_MS of activity —
    /// never per request. Usage buckets make pacing restart-safe.
    /// Snapshot under the inner lock; caller drops it and calls
    /// `finish_save` so the fsync never runs under the state mutex.
    fn maybe_save(
        &self,
        inner: &mut Inner,
        now_ms: u64,
        force: bool,
    ) -> Option<(u64, PathBuf, String)> {
        if !inner.dirty {
            return None;
        }
        if !force && now_ms.saturating_sub(inner.last_save_ms) < SAVE_THROTTLE_MS {
            return None;
        }
        let Some(path) = &self.path else {
            inner.dirty = false;
            return None;
        };
        let persisted = Persisted {
            estimates: inner
                .estimates
                .iter()
                .map(|((p, m), e)| (model_key(p, m), e.clone()))
                .collect(),
            cooldowns: inner
                .cooldowns
                .iter()
                .map(|((p, m, a), c)| (cooldown_key(p, m, a), c.clone()))
                .collect(),
            usage: inner
                .usage
                .iter()
                .filter_map(|((p, m, a), events)| {
                    let buckets = aggregate_usage(events, now_ms);
                    (!buckets.is_empty()).then(|| (cooldown_key(p, m, a), buckets))
                })
                .collect(),
        };
        let text = serde_json::to_string(&persisted).ok()?;
        inner.dirty = false;
        inner.last_save_ms = now_ms;
        inner.save_seq += 1;
        Some((inner.save_seq, path.clone(), text))
    }

    /// Write a snapshot taken by `maybe_save`, outside the inner lock:
    /// fsync under the state mutex stalled every concurrent pacing
    /// decision behind disk latency. Writes are sequenced so an older
    /// snapshot can never land after a newer one; a failed write
    /// re-marks the state dirty for the next save.
    fn finish_save(&self, pending: Option<(u64, PathBuf, String)>) {
        let Some((seq, path, text)) = pending else { return };
        let mut written = self.written_seq.lock().unwrap_or_else(|e| e.into_inner());
        if seq <= *written {
            return;
        }
        // write_secret_file: unique tmp + fsync + rename + dir fsync.
        if crate::write_secret_file(&path, &text).is_ok() {
            *written = seq;
        } else {
            drop(written);
            self.lock().dirty = true;
        }
    }

    /// Force-persist now (shutdown / operator action), bypassing throttle.
    pub fn flush(&self, now_ms: u64) {
        let mut inner = self.lock();
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, true);

        drop(inner);

        self.finish_save(pending);
    }

    /// Window usage snapshot for one key+model across every dimension.
    /// Events are time-ordered (push clamps to the deque tail, restore
    /// sorts), so each window is a binary search for its first event
    /// plus a prefix-sum difference: O(log n) per dimension instead of
    /// walking up to MAX_EVENTS_PER_KEY events under the global lock on
    /// every success. Semantics match the old scan exactly: an event
    /// counts when `now - at < window` (future events count, age 0).
    fn snapshot(inner: &Inner, key: &(String, String, String), now_ms: u64) -> HashMap<Dimension, u64> {
        let mut out: HashMap<Dimension, u64> =
            Dimension::all().into_iter().map(|d| (d, 0)).collect();
        let Some(events) = inner.usage.get(key) else { return out };
        let Some(last) = events.back() else { return out };
        for dim in Dimension::all() {
            // First index with at_ms > now - window (saturating: a
            // window wider than now includes everything from 0).
            let cutoff = now_ms.saturating_sub(dim.window_ms());
            let (mut lo, mut hi) = (0usize, events.len());
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if events[mid].at_ms <= cutoff && now_ms >= dim.window_ms() {
                    lo = mid + 1;
                } else if now_ms < dim.window_ms() {
                    hi = 0;
                    break;
                } else {
                    hi = mid;
                }
            }
            let (before_count, before_tokens) = if lo == 0 {
                // Everything counts, but pruned prefix sums are
                // absolute: subtract the deque head's predecessors.
                match events.front() {
                    Some(first) => (
                        first.cum_count.saturating_sub(first.count),
                        first.cum_tokens.saturating_sub(first.tokens),
                    ),
                    None => (0, 0),
                }
            } else {
                let prev = &events[lo - 1];
                (prev.cum_count, prev.cum_tokens)
            };
            let value = if dim.is_tokens() {
                last.cum_tokens.saturating_sub(before_tokens)
            } else {
                last.cum_count.saturating_sub(before_count)
            };
            out.insert(dim, value);
        }
        out
    }

    fn prune_usage(inner: &mut Inner, key: &(String, String, String), now_ms: u64) {
        if let Some(events) = inner.usage.get_mut(key) {
            let cutoff = now_ms.saturating_sub(USAGE_RETENTION_MS);
            while events.front().is_some_and(|e| e.at_ms <= cutoff) {
                events.pop_front();
            }
            while events.len() > MAX_EVENTS_PER_KEY {
                events.pop_front();
            }
        }
    }

    fn estimate_mut<'a>(
        inner: &'a mut Inner,
        provider: &str,
        model: &str,
    ) -> &'a mut ModelEstimate {
        if inner.estimates.len() >= MAX_MODELS
            && !inner.estimates.contains_key(&(provider.to_string(), model.to_string()))
        {
            // Evict the least recently updated model.
            if let Some(victim) = inner
                .estimates
                .iter()
                .min_by_key(|(_, e)| e.last_429_at_ms.unwrap_or(0))
                .map(|(k, _)| k.clone())
            {
                inner.estimates.remove(&victim);
            }
        }
        inner
            .estimates
            .entry((provider.to_string(), model.to_string()))
            .or_default()
    }

    /// Widen a stale bound once (tier may have changed while idle).
    fn widen_if_stale(interval: &mut Interval, now_ms: u64) {
        if interval.updated_at_ms > 0
            && now_ms.saturating_sub(interval.updated_at_ms) > STALE_BOUND_MS
        {
            interval.lower /= 2;
            interval.upper = interval.upper.map(|u| u.saturating_mul(2));
            interval.updated_at_ms = now_ms;
        }
    }

    /// A request succeeded: record usage, raise every dimension's lower
    /// bound to the observed window usage, clear cooldown/probe, decay
    /// the adaptive ladder. Authoritative limit headers pin the interval.
    pub fn record_success(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        tokens: u64,
        signal: Option<&RateLimitSignal>,
        now_ms: u64,
    ) {
        self.record_success_since(provider, model, account, tokens, signal, now_ms, now_ms);
    }

    /// `started_ms` is when the attempt dispatched: a success that
    /// was already in flight when a 429 cooldown landed proves only
    /// pre-cooldown health and must not clear that cooldown.
    #[allow(clippy::too_many_arguments)]
    pub fn record_success_since(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        tokens: u64,
        signal: Option<&RateLimitSignal>,
        now_ms: u64,
        started_ms: u64,
    ) {
        let mut inner = self.lock();
        let key = (provider.to_string(), model.to_string(), account.to_string());
        if inner.usage.len() >= MAX_USAGE_KEYS && !inner.usage.contains_key(&key) {
            if let Some(victim) = inner
                .last_used_ms
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(k, _)| k.clone())
            {
                inner.usage.remove(&victim);
                inner.last_used_ms.remove(&victim);
                inner.snapshot_cache.remove(&victim);
            }
        }
        {
            let events = inner.usage.entry(key.clone()).or_default();
            // Monotonic per key: a backwards clock step must not break
            // the time ordering snapshot's binary search relies on.
            // Clamping to the tail is conservative (usage lingers).
            let (at_ms, cum_count, cum_tokens) = match events.back() {
                Some(last) => (
                    now_ms.max(last.at_ms),
                    last.cum_count.saturating_add(1),
                    last.cum_tokens.saturating_add(tokens),
                ),
                None => (now_ms, 1, tokens),
            };
            events.push_back(UsageEvent { at_ms, tokens, count: 1, cum_count, cum_tokens });
        }
        Self::prune_usage(&mut inner, &key, now_ms);
        inner.last_used_ms.insert(key.clone(), now_ms);
        let usage = Self::snapshot(&inner, &key, now_ms);
        let estimate = Self::estimate_mut(&mut inner, provider, model);
        estimate.successes += 1;
        for dim in Dimension::all() {
            let observed = usage[&dim];
            if observed == 0 {
                continue;
            }
            let interval = estimate.dims.entry(dim).or_default();
            Self::widen_if_stale(interval, now_ms);
            if interval.upper.is_some_and(|upper| observed > upper) {
                // Success above the proven ceiling: tier changed or the
                // bucket is shared differently than assumed. Reset the
                // ceiling, keep the new proven floor.
                interval.upper = None;
                interval.contradictions += 1;
            }
            if observed > interval.lower {
                interval.lower = observed;
                interval.samples += 1;
                interval.updated_at_ms = now_ms;
            }
        }
        let mut remaining_cooldown_set = false;
        if let Some(signal) = signal {
            // Pin every bucket's stated limit (token bucket included),
            // corroborated against proven usage.
            let mut pins: Vec<(Dimension, u64)> = signal
                .buckets
                .iter()
                .filter_map(|b| Some((b.dimension?, b.limit?)))
                .collect();
            if pins.is_empty() {
                if let (Some(dim), Some(limit)) = (signal.dimension, signal.limit) {
                    pins.push((dim, limit));
                }
            }
            for (dim, limit) in pins {
                let observed = usage[&dim];
                let interval = estimate.dims.entry(dim).or_default();
                if limit == 0 || limit < observed || limit < interval.lower {
                    // A stated limit below the proven floor contradicts
                    // successes the provider already allowed: pinning it
                    // let alternating lying limits (2,3,2,3...) lower the
                    // floor and arm pacing from success headers alone.
                    interval.contradictions += 1;
                } else if interval.lower == limit && interval.upper == Some(limit) {
                    // Corroborating pin: count it, so a header-exact
                    // interval earns pacing/headroom trust from repeated
                    // truthful headers instead of waiting for a real 429.
                    interval.samples += 1;
                    interval.updated_at_ms = now_ms;
                } else {
                    interval.lower = limit;
                    interval.upper = Some(limit);
                    interval.samples += 1;
                    interval.updated_at_ms = now_ms;
                }
            }
            // remaining=0 on a success: the next request would 429.
            // Cool until the stated reset (bounded by the window).
            for bucket in &signal.buckets {
                if bucket.remaining == Some(0) {
                    if let (Some(dim), Some(reset)) = (bucket.dimension, bucket.reset_at_ms) {
                        let cap = now_ms.saturating_add(dim.window_ms());
                        let until = reset.min(cap);
                        if until > now_ms {
                            let entry = inner.cooldowns.entry(key.clone()).or_insert(Cooldown {
                                until_ms: 0,
                                set_at_ms: now_ms,
                                level: 0,
                                probe_until_ms: 0,
                                reason: dim.name().to_string(),
                                authoritative: true,
                            });
                            entry.until_ms = entry.until_ms.max(until);
                            remaining_cooldown_set = true;
                            entry.set_at_ms = now_ms;
                        }
                    }
                }
            }
        }
        if let Some(cooldown) = inner.cooldowns.get_mut(&key) {
            if !remaining_cooldown_set && started_ms >= cooldown.set_at_ms {
                cooldown.until_ms = 0;
                cooldown.probe_until_ms = 0;
                cooldown.level = cooldown.level.saturating_sub(1);
            }
        }
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, false);

        drop(inner);

        self.finish_save(pending);
    }

    /// A 429 landed on this key+model. Returns the cooldown expiry (ms).
    /// `est_tokens` is the refused request's estimated token cost, used
    /// for token-dimension upper bounds (limit < usage + est).
    pub fn record_rate_limited(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        est_tokens: u64,
        signal: &RateLimitSignal,
        now_ms: u64,
    ) -> u64 {
        let mut inner = self.lock();
        let key = (provider.to_string(), model.to_string(), account.to_string());
        let usage = Self::snapshot(&inner, &key, now_ms);
        let estimate = Self::estimate_mut(&mut inner, provider, model);
        estimate.rate_limited += 1;
        estimate.last_429_at_ms = Some(now_ms);
        estimate.last_429_source = Some(if signal.source.is_empty() {
            "unattributed".into()
        } else {
            signal.source.clone()
        });

        // Attribution: provider-named dimension wins; a stated limit pins
        // the interval outright. Otherwise every dimension that cannot be
        // exonerated and is near-maximally saturated is tightened: an
        // unattributed 429 is a disjunction, and when RPM and TPM are
        // equally saturated (constant token size) no evidence separates
        // them. Tightening both is operationally equivalent and
        // self-corrects via contradiction reset if traffic shape changes.
        // A named dimension whose bucket still has remaining is not
        // the binding one (daily 429 + healthy RPM headers): do not
        // attribute the refusal to it.
        let binding_dimension = signal.dimension.filter(|dim| {
            signal
                .buckets
                .iter()
                .find(|b| b.dimension == Some(*dim))
                .is_none_or(|b| b.remaining.is_none_or(|r| r == 0))
        });
        let attributed_dims: Vec<Dimension> = match binding_dimension {
            Some(dim) => vec![dim],
            None => {
                let mut scored: Vec<(Dimension, f64)> = Dimension::all()
                    .into_iter()
                    .filter_map(|dim| {
                        let observed = usage[&dim];
                        let interval = estimate.dims.get(&dim);
                        let lower = interval.map(|i| i.lower).unwrap_or(0);
                        // Exonerated: usage below the proven floor cannot
                        // be the dimension that refused.
                        let projected = if dim.is_tokens() {
                            observed.saturating_add(est_tokens.max(1))
                        } else {
                            observed + 1
                        };
                        if lower > 0 && projected <= lower {
                            return None;
                        }
                        let reference = interval
                            .and_then(|i| i.upper)
                            .unwrap_or_else(|| lower.max(observed).max(1));
                        let saturation = projected as f64 / reference.max(1) as f64;
                        Some((dim, saturation * dim.attribution_prior()))
                    })
                    .collect();
                scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let top = scored.first().map(|(_, score)| *score).unwrap_or(0.0);
                scored
                    .into_iter()
                    .filter(|(_, score)| *score >= top * 0.95)
                    .take(3)
                    .map(|(dim, _)| dim)
                    .collect()
            }
        };
        estimate.last_429_dimension = attributed_dims.first().copied();
        for dim in &attributed_dims {
            let dim = *dim;
            let observed = usage[&dim];
            let interval = estimate.dims.entry(dim).or_default();
            Self::widen_if_stale(interval, now_ms);
            // signal.limit belongs to the bucket that stated it. Applying
            // it to a heuristically attributed dimension pinned the
            // requests limit (10) onto TPM as [10,10] tokens.
            let stated_limit = if binding_dimension == Some(dim) {
                signal.limit.filter(|limit| *limit > 0)
            } else {
                None
            };
            if let Some(limit) = stated_limit {
                interval.lower = limit;
                interval.upper = Some(limit);
            } else {
                let ceiling = if dim.is_tokens() {
                    observed.saturating_add(est_tokens.max(1)).saturating_sub(1)
                } else {
                    observed
                };
                if ceiling < interval.lower {
                    // Refused below the proven floor: shared bucket or
                    // tier drop. Reset the floor, keep the new ceiling.
                    interval.lower = 0;
                    interval.contradictions += 1;
                }
                interval.upper = Some(match interval.upper {
                    Some(upper) => upper.min(ceiling),
                    None => ceiling,
                });
            }
            interval.samples += 1;
            if binding_dimension.is_some() {
                interval.attributed_429s += 1;
            } else {
                interval.heuristic_429s += 1;
            }
            interval.updated_at_ms = now_ms;
        }
        let attributed = attributed_dims.first().copied();
        for bucket in &signal.buckets {
            if let (Some(dim), Some(limit)) = (bucket.dimension, bucket.limit) {
                if limit > 0 && !attributed_dims.contains(&dim) {
                    let interval = estimate.dims.entry(dim).or_default();
                    if usage[&dim] <= limit && limit >= interval.lower {
                        if interval.lower != limit || interval.upper != Some(limit) {
                            interval.lower = limit;
                            interval.upper = Some(limit);
                        }
                        interval.samples += 1;
                        interval.updated_at_ms = now_ms;
                    }
                }
            }
        }

        // Cooldown: authoritative reset wins; else adaptive ladder.
        let level = inner
            .cooldowns
            .get(&key)
            .map(|c| {
                // Escalate only when refusals cluster; a refusal long
                // after the last cooldown restarts the ladder.
                if now_ms.saturating_sub(c.until_ms) < 3_600_000 {
                    (c.level + 1).min(ADAPTIVE_STEPS_MS.len() - 1)
                } else {
                    0
                }
            })
            .unwrap_or(0);
        let explicit_until = signal.capped_cooldown_until_ms(now_ms);
        let until = explicit_until
            .unwrap_or_else(|| now_ms.saturating_add(ADAPTIVE_STEPS_MS[level]));
        // A later adaptive verdict must not shorten a standing
        // cooldown; an explicit authoritative reset supersedes.
        let until = if explicit_until.is_none() {
            inner
                .cooldowns
                .get(&key)
                .map(|c| c.until_ms.max(until))
                .unwrap_or(until)
        } else {
            until
        };
        if inner.cooldowns.len() >= MAX_COOLDOWNS && !inner.cooldowns.contains_key(&key) {
            inner.cooldowns.retain(|_, c| c.until_ms > now_ms);
        }
        inner.cooldowns.insert(
            key,
            Cooldown {
                until_ms: until,
                set_at_ms: now_ms,
                level,
                probe_until_ms: 0,
                reason: attributed.map(|d| d.name().to_string()).unwrap_or_default(),
                authoritative: explicit_until.is_some(),
            },
        );
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, true);

        drop(inner);

        self.finish_save(pending);
        until
    }

    /// Remaining cooldown for key+model (0 = usable). After expiry the
    /// first caller to claim the probe owns it; concurrent callers see
    /// the probe claim as remaining cooldown (half-open).
    pub fn cooldown_remaining_ms(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        now_ms: u64,
    ) -> u64 {
        let inner = self.lock();
        let key = (provider.to_string(), model.to_string(), account.to_string());
        match inner.cooldowns.get(&key) {
            Some(c) if c.until_ms > now_ms => c.until_ms - now_ms,
            Some(c) if c.probe_until_ms > now_ms => c.probe_until_ms - now_ms,
            _ => 0,
        }
    }

    /// Claim the half-open probe for an expired cooldown. Returns true
    /// when this caller may dispatch (no cooldown, or probe claimed).
    pub fn try_claim_probe(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        now_ms: u64,
    ) -> bool {
        let mut inner = self.lock();
        let key = (provider.to_string(), model.to_string(), account.to_string());
        match inner.cooldowns.get_mut(&key) {
            None => true,
            Some(c) if c.until_ms > now_ms => false,
            Some(c) if c.until_ms == 0 => true,
            Some(c) if c.probe_until_ms > now_ms => false,
            Some(c) => {
                c.probe_until_ms = now_ms.saturating_add(PROBE_CLAIM_MS);
                true
            }
        }
    }

    /// Release a probe claim that never dispatched (quota denial
    /// after the claim must not burn the half-open slot).
    pub fn release_probe(&self, provider: &str, model: &str, account: &str) {
        let mut inner = self.lock();
        if let Some(c) = inner
            .cooldowns
            .get_mut(&(provider.to_string(), model.to_string(), account.to_string()))
        {
            c.probe_until_ms = 0;
        }
    }

    /// Pacing verdict for dispatching on this key+model now.
    /// `user_limit` resolves operator-configured caps per dimension;
    /// estimates never raise them. Returns `Some(retry_after_ms)` when
    /// pacing says wait/skip this key.
    /// Combined pacing + headroom with one usage snapshot (selection hot path).
    pub fn assess(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        est_tokens: u64,
        user_limit: impl Fn(Dimension) -> Option<u64>,
        now_ms: u64,
    ) -> (Option<u64>, f64) {
        let mut inner = self.lock();
        let key = (provider.to_string(), model.to_string(), account.to_string());
        let bucket = now_ms / 1_000;
        let event_len = inner.usage.get(&key).map(|e| e.len()).unwrap_or(0);
        let usage = match inner.snapshot_cache.get(&key) {
            Some((cached_bucket, cached_len, usage))
                if *cached_bucket == bucket && *cached_len == event_len =>
            {
                usage.clone()
            }
            _ => {
                let usage = Self::snapshot(&inner, &key, now_ms);
                // Bounded like the usage map it mirrors: assess() is
                // reachable with caller-influenced model names, so the
                // cache must not outgrow MAX_USAGE_KEYS.
                if inner.snapshot_cache.len() >= MAX_USAGE_KEYS
                    && !inner.snapshot_cache.contains_key(&key)
                {
                    if let Some(victim) = inner
                        .snapshot_cache
                        .iter()
                        .min_by_key(|(_, (cached_bucket, _, _))| *cached_bucket)
                        .map(|(k, _)| k.clone())
                    {
                        inner.snapshot_cache.remove(&victim);
                    }
                }
                inner
                    .snapshot_cache
                    .insert(key.clone(), (bucket, event_len, usage.clone()));
                usage
            }
        };
        let estimate = inner.estimates.get(&(provider.to_string(), model.to_string()));
        let mut block: Option<u64> = None;
        let mut score = 1.0f64;
        for dim in Dimension::all() {
            let projected = if dim.is_tokens() {
                usage[&dim].saturating_add(est_tokens.max(1))
            } else {
                usage[&dim] + 1
            };
            let user = user_limit(dim);
            let interval = estimate.and_then(|e| e.dims.get(&dim));
            // Pacing only from learned tight intervals: user limits are
            // enforced exactly by QuotaTracker (with its reset semantics),
            // duplicating them here would break operator reset. A learned
            // cap below the user limit still paces; estimates never raise
            // a user limit because the quota gate remains authoritative.
            // Per-window policy: only second/minute windows pace.
            // Hour-and-longer windows squeeze until the provider 429s.
            let pace_cap = if dim.paced() {
                interval
                    .filter(|i| i.tight() && i.samples >= 3 && i.confidence() >= 0.3)
                    .map(|i| {
                        // Floor of 1: cap=0.95*1 deadlocked RPM=1
                        // forever (projected 1 > 0.95 at any usage).
                        (i.lower as f64 * 0.95)
                            .max(1.0)
                            .min(user.map(|u| u as f64).unwrap_or(f64::MAX))
                    })
            } else {
                None
            };
            if let Some(cap) = pace_cap {
                // A single request larger than the pace cap cannot be
                // paced smaller; at zero usage it must go or deadlock.
                if projected as f64 > cap && usage[&dim] > 0 {
                    // Wait until enough recorded usage ages out of
                    // the window for this request to fit the cap —
                    // the honest reset, not a spacing guess.
                    let excess = usage[&dim] as f64 + (projected - usage[&dim]) as f64 - cap;
                    let mut freed = 0f64;
                    let mut wait = dim.window_ms();
                    if let Some(events) = inner.usage.get(&key) {
                        for event in events.iter() {
                            let age = now_ms.saturating_sub(event.at_ms);
                            if age >= dim.window_ms() {
                                continue;
                            }
                            freed += if dim.is_tokens() {
                                event.tokens as f64
                            } else {
                                event.count as f64
                            };
                            if freed >= excess {
                                wait = dim.window_ms().saturating_sub(age).max(100);
                                break;
                            }
                        }
                    }
                    block = Some(block.map_or(wait, |known: u64| known.max(wait)));
                }
            }
            // Headroom only against a real cap: a user limit, or a tight
            // learned interval. A bare lower bound is a floor the provider
            // has already proven it allows, not a ceiling — treating it as
            // a cap scored every just-used key 0 and forced rotation away
            // from warm caches after a single request.
            let headroom_cap = user.or_else(|| {
                interval
                    .filter(|i| i.tight() && i.samples >= 3 && i.lower > 0)
                    .map(|i| i.lower)
            });
            if let Some(cap) = headroom_cap.filter(|c| *c > 0) {
                let remaining = 1.0 - (usage[&dim] as f64 / cap as f64).min(1.0);
                score = score.min(remaining);
            }
        }
        if block.is_some() {
            if let Some(estimate) =
                inner.estimates.get_mut(&(provider.to_string(), model.to_string()))
            {
                estimate.gateway_pacing_blocks += 1;
            }
        }
        (block, score)
    }

    /// Pacing verdict for dispatching on this key+model now.
    /// `user_limit` resolves operator-configured caps per dimension;
    /// estimates never raise them. Returns `Some(retry_after_ms)` when
    /// pacing says wait/skip this key.
    pub fn pacing_block_ms(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        est_tokens: u64,
        user_limit: impl Fn(Dimension) -> Option<u64>,
        now_ms: u64,
    ) -> Option<u64> {
        self.assess(provider, model, account, est_tokens, user_limit, now_ms).0
    }

    /// Headroom score in [0,1] for selection: the tightest dimension's
    /// remaining fraction against user limit or proven lower bound.
    pub fn headroom(
        &self,
        provider: &str,
        model: &str,
        account: &str,
        user_limit: impl Fn(Dimension) -> Option<u64>,
        now_ms: u64,
    ) -> f64 {
        self.assess(provider, model, account, 1, user_limit, now_ms).1
    }

    pub fn last_used_ms(&self, provider: &str, model: &str, account: &str) -> u64 {
        let inner = self.lock();
        inner
            .last_used_ms
            .get(&(provider.to_string(), model.to_string(), account.to_string()))
            .copied()
            .unwrap_or(0)
    }

    /// Interval lookup (tests + observability).
    pub fn interval(&self, provider: &str, model: &str, dim: Dimension) -> Option<Interval> {
        let inner = self.lock();
        inner
            .estimates
            .get(&(provider.to_string(), model.to_string()))
            .and_then(|e| e.dims.get(&dim).cloned())
    }

    /// Operator reset: clear cooldowns, observed usage, and learned
    /// intervals for the scope. Learned intervals are estimates, not
    /// truth: a poisoned one must be resettable (the escape hatch).
    pub fn reset(&self, provider: Option<&str>, account: Option<&str>, now_ms: u64) {
        let mut inner = self.lock();
        let matches = |p: &str, a: &str| {
            provider.is_none_or(|want| want == p) && account.is_none_or(|want| want == a)
        };
        inner.cooldowns.retain(|(p, _, a), _| !matches(p, a));
        inner
            .estimates
            .retain(|(p, _), _| provider.is_some_and(|want| want != p));
        inner.usage.retain(|(p, _, a), _| !matches(p, a));
        inner.snapshot_cache.retain(|(p, _, a), _| !matches(p, a));
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, true);

        drop(inner);

        self.finish_save(pending);
    }

    /// Observability snapshot for the API/dashboard (Eli builds the UI).
    /// Learned/header windows for one provider with trailing observed
    /// usage, for quota surfaces: a provider actively sending
    /// rate-limit headers must not render as fake-empty/zero.
    pub fn observed_windows(&self, provider: &str, now_ms: u64) -> Vec<Value> {
        self.observed_windows_scoped(provider, None, now_ms)
    }

    /// Per-account observed windows: `used` counts only this account's
    /// events. Copying the provider total into every account row made
    /// dashboards triple-count multi-account providers.
    pub fn observed_windows_for_account(
        &self,
        provider: &str,
        account: &str,
        now_ms: u64,
    ) -> Vec<Value> {
        self.observed_windows_scoped(provider, Some(account), now_ms)
    }

    /// Longest live learned cooldown for one account across models
    /// (0 = usable), so usage verdicts stop claiming `allowed` while
    /// the account is learned-cooling.
    pub fn cooldown_remaining_for_account(
        &self,
        provider: &str,
        account: &str,
        now_ms: u64,
    ) -> u64 {
        let inner = self.lock();
        inner
            .cooldowns
            .iter()
            .filter(|((p, _, a), _)| p == provider && a == account)
            .map(|(_, c)| c.until_ms.saturating_sub(now_ms))
            .max()
            .unwrap_or(0)
    }

    fn observed_windows_scoped(
        &self,
        provider: &str,
        account: Option<&str>,
        now_ms: u64,
    ) -> Vec<Value> {
        let inner = self.lock();
        let mut out = Vec::new();
        for dim in Dimension::all() {
            let mut requests = 0u64;
            let mut tokens = 0u64;
            let mut seen = false;
            for ((p, _, a), events) in inner.usage.iter() {
                if p != provider || account.is_some_and(|want| want != a) {
                    continue;
                }
                for event in events {
                    if now_ms.saturating_sub(event.at_ms) < dim.window_ms() {
                        seen = true;
                        requests += event.count;
                        tokens += event.tokens;
                    }
                }
            }
            // The binding learned interval for this dimension: the
            // tightest stated ceiling across models, not the smallest
            // lower bound (a usage floor is not a limit).
            let interval = inner
                .estimates
                .iter()
                .filter(|((p, _), _)| p == provider)
                .filter_map(|(_, e)| e.dims.get(&dim))
                .min_by_key(|i| i.upper.unwrap_or(u64::MAX));
            if !seen && interval.is_none() {
                continue;
            }
            let used = if dim.is_tokens() { tokens } else { requests };
            // Contract for dashboard consumers: `limit` is the stated
            // ceiling (`limitUpper`) or null — never the lower bound
            // dressed as a limit. `learned` is true only when a real
            // ceiling exists; a bare floor is `observed`.
            let learned = interval.is_some_and(|i| i.upper.is_some());
            out.push(serde_json::json!({
                "name": match dim {
                    Dimension::RpMonth => "rp_month",
                    Dimension::TpMonth => "tp_month",
                    other => other.name(),
                },
                "unit": if dim.is_tokens() { "tokens" } else { "requests" },
                "used": used,
                "limit": interval.and_then(|i| i.upper),
                "limitLower": interval.map(|i| i.lower),
                "limitUpper": interval.and_then(|i| i.upper),
                "confidence": interval.map(|i| (i.confidence() * 1000.0).round() / 1000.0),
                "samples": interval.map(|i| i.samples),
                "learned": learned,
                "source": if learned { "learned" } else { "observed" },
            }));
        }
        out
    }

    pub fn has_learned(&self, provider: &str) -> bool {
        let inner = self.lock();
        inner.estimates.keys().any(|(p, _)| p == provider)
            || inner.usage.keys().any(|(p, _, _)| p == provider)
    }

    pub fn snapshot_json(&self, now_ms: u64) -> Value {
        let inner = self.lock();
        let mut models: Vec<Value> = inner
            .estimates
            .iter()
            .map(|((provider, model), estimate)| {
                let dims: serde_json::Map<String, Value> = estimate
                    .dims
                    .iter()
                    .map(|(dim, interval)| {
                        (
                            dim.name().to_string(),
                            serde_json::json!({
                                "lower": interval.lower,
                                "upper": interval.upper,
                                "confidence": (interval.confidence() * 1000.0).round() / 1000.0,
                                "samples": interval.samples,
                                "attributed429s": interval.attributed_429s,
                                "heuristic429s": interval.heuristic_429s,
                                "contradictions": interval.contradictions,
                                "updatedAtMs": interval.updated_at_ms,
                            }),
                        )
                    })
                    .collect();
                serde_json::json!({
                    "provider": provider,
                    "model": model,
                    "successes": estimate.successes,
                    "rateLimited": estimate.rate_limited,
                    "gatewayPacingBlocks": estimate.gateway_pacing_blocks,
                    "last429AtMs": estimate.last_429_at_ms,
                    "last429Dimension": estimate.last_429_dimension.map(|d| d.name()),
                    "last429Source": estimate.last_429_source,
                    "dimensions": dims,
                })
            })
            .collect();
        models.sort_by(|a, b| {
            (a["provider"].as_str(), a["model"].as_str())
                .cmp(&(b["provider"].as_str(), b["model"].as_str()))
        });
        let mut cooldowns: Vec<Value> = inner
            .cooldowns
            .iter()
            .filter(|(_, c)| c.until_ms > now_ms || c.probe_until_ms > now_ms)
            .map(|((provider, model, account), c)| {
                serde_json::json!({
                    "provider": provider,
                    "model": model,
                    "account": account,
                    "cooldownRemainingMs": c.until_ms.saturating_sub(now_ms),
                    "probeClaimed": c.probe_until_ms > now_ms,
                    "level": c.level,
                    "reason": c.reason,
                    "blockedByEstimate": !c.authoritative,
                    "estimateConfidence": Dimension::from_name(&c.reason)
                        .and_then(|dim| {
                            inner
                                .estimates
                                .get(&(provider.clone(), model.clone()))
                                .and_then(|e| e.dims.get(&dim))
                                .map(|i| (i.confidence() * 1000.0).round() / 1000.0)
                        }),
                })
            })
            .collect();
        cooldowns.sort_by_key(|c| std::cmp::Reverse(c["cooldownRemainingMs"].as_u64().unwrap_or(0)));
        serde_json::json!({ "models": models, "cooldowns": cooldowns })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(dim: Option<Dimension>) -> RateLimitSignal {
        RateLimitSignal { dimension: dim, source: "test".into(), ..Default::default() }
    }

    #[test]
    fn retry_after_seconds_and_http_date() {
        assert_eq!(parse_retry_after("30", 1_000), Some(30_000));
        // Wed, 21 Oct 2015 07:28:00 GMT == 1445412480s
        let now = 1_445_412_450_000;
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT", now),
            Some(30_000)
        );
        assert_eq!(parse_retry_after("soon", now), None);
        // Broken reset headers cannot ban forever.
        assert_eq!(parse_reset_ms("inf", now), None);
        assert_eq!(parse_reset_ms("1e999", now), None);
        assert_eq!(parse_reset_ms("-5", now), None);
        assert_eq!(
            parse_reset_ms("99999999999999", now),
            Some(now + 31 * 86_400_000)
        );
        assert_eq!(parse_duration_ms("inf"), None);
    }

    #[test]
    fn openai_and_groq_header_variants() {
        let now = 1_000_000;
        let s = parse_signal(
            [
                ("x-ratelimit-limit-requests", "60"),
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "6m0s"),
                ("x-ratelimit-limit-tokens", "100000"),
                ("x-ratelimit-remaining-tokens", "50000"),
                ("x-ratelimit-reset-tokens", "1m0s"),
            ],
            None,
            "",
            now,
        );
        assert_eq!(s.dimension, Some(Dimension::Rpm));
        assert_eq!(s.limit, Some(60));
        assert_eq!(s.remaining, Some(0));
        assert_eq!(s.reset_at_ms, Some(now + 360_000));
    }

    #[test]
    fn anthropic_header_variant_iso_reset() {
        let now = 1_445_412_450_000;
        let s = parse_signal(
            [
                ("anthropic-ratelimit-requests-limit", "50"),
                ("anthropic-ratelimit-requests-remaining", "10"),
                ("anthropic-ratelimit-tokens-limit", "40000"),
                ("anthropic-ratelimit-tokens-remaining", "0"),
                ("anthropic-ratelimit-tokens-reset", "2015-10-21T07:28:00Z"),
                ("retry-after", "30"),
            ],
            None,
            "",
            now,
        );
        assert_eq!(s.dimension, Some(Dimension::Tpm));
        assert_eq!(s.limit, Some(40_000));
        assert_eq!(s.retry_after_ms, Some(30_000));
        assert_eq!(s.cooldown_until_ms(now), Some(now + 30_000));
    }

    #[test]
    fn gemini_body_metric_and_retry_delay() {
        let body = serde_json::json!({
            "error": {
                "code": 429,
                "message": "Quota exceeded for metric: generativelanguage.googleapis.com/generate_content_free_tier_per_day, limit: 10",
                "details": [
                    {"quotaMetric": "generativelanguage.googleapis.com/generate_content_free_tier_per_day"},
                    {"retryDelay": "37s"}
                ]
            }
        });
        let text = body.to_string();
        let s = parse_signal([], Some(&body), &text, 0);
        assert_eq!(s.dimension, Some(Dimension::Rpd));
        assert_eq!(s.limit, Some(10));
        assert_eq!(s.retry_after_ms, Some(37_000));
    }

    #[test]
    fn interval_narrows_pooled_across_keys() {
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        // Key A proves 40 rpm achievable; key B gets refused at 60.
        for i in 0..40 {
            limiter.record_success("p", "m", "a", 100, None, now + i);
        }
        for i in 0..60 {
            limiter.record_success("p", "m", "b", 100, None, now + i);
        }
        limiter.record_rate_limited("p", "m", "b", 100, &signal(Some(Dimension::Rpm)), now + 100);
        let interval = limiter.interval("p", "m", Dimension::Rpm).unwrap();
        assert_eq!(interval.lower, 60);
        assert_eq!(interval.upper, Some(60));
        assert!(interval.confidence() > 0.5);
    }

    #[test]
    fn unattributed_429_attributes_to_saturated_minute_window() {
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        for i in 0..30 {
            limiter.record_success("p", "m", "a", 10, None, now + i * 10);
        }
        limiter.record_rate_limited("p", "m", "a", 10, &RateLimitSignal::default(), now + 1_000);
        let rpm = limiter.interval("p", "m", Dimension::Rpm).unwrap();
        assert_eq!(rpm.upper, Some(30));
        assert_eq!(rpm.heuristic_429s, 1);
        // Daily dimension must not be falsely capped at 30.
        let rpd = limiter.interval("p", "m", Dimension::Rpd).unwrap();
        assert_eq!(rpd.upper, None);
    }

    #[test]
    fn contradiction_resets_dimension() {
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        for i in 0..60 {
            limiter.record_success("p", "m", "a", 10, None, now + i);
        }
        limiter.record_rate_limited("p", "m", "a", 10, &signal(Some(Dimension::Rpm)), now + 100);
        // Tier upgrade: 80 successes in a later minute contradict upper=60.
        let later = now + 120_000;
        for i in 0..80 {
            limiter.record_success("p", "m", "a", 10, None, later + i);
        }
        let interval = limiter.interval("p", "m", Dimension::Rpm).unwrap();
        assert_eq!(interval.lower, 80);
        assert_eq!(interval.upper, None);
        assert!(interval.contradictions >= 1);
    }

    #[test]
    fn cooldown_persists_and_half_open_probe_is_single() {
        let dir = tempfile::tempdir().unwrap();
        let now = 10_000_000;
        {
            let limiter = SmartRateLimiter::new(Some(dir.path()));
            let mut s = signal(Some(Dimension::Rpm));
            s.retry_after_ms = Some(60_000);
            let until = limiter.record_rate_limited("p", "m", "a", 10, &s, now);
            assert_eq!(until, now + 60_000);
        }
        let limiter = SmartRateLimiter::new(Some(dir.path()));
        assert_eq!(limiter.cooldown_remaining_ms("p", "m", "a", now), 60_000);
        assert!(!limiter.try_claim_probe("p", "m", "a", now));
        // After expiry exactly one probe claims.
        assert!(limiter.try_claim_probe("p", "m", "a", now + 61_000));
        assert!(!limiter.try_claim_probe("p", "m", "a", now + 61_000));
        assert!(limiter.cooldown_remaining_ms("p", "m", "a", now + 61_000) > 0);
        // Success clears the claim.
        limiter.record_success("p", "m", "a", 10, None, now + 62_000);
        assert_eq!(limiter.cooldown_remaining_ms("p", "m", "a", now + 62_000), 0);
    }

    #[test]
    fn user_limit_overrides_estimate_in_pacing() {
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        // Tight learned interval at 60 rpm; a user cap of 1000 must not
        // raise pacing above the learned cap.
        for i in 0..60 {
            limiter.record_success("p", "m", "a", 10, None, now + i);
        }
        limiter.record_rate_limited("p", "m", "a", 10, &signal(Some(Dimension::Rpm)), now + 100);
        let later = now + 120_000;
        for i in 0..57 {
            limiter.record_success("p", "m", "a", 10, None, later + i);
        }
        assert!(limiter
            .pacing_block_ms(
                "p", "m", "a", 10,
                |dim| (dim == Dimension::Rpm).then_some(1000),
                later + 100,
            )
            .is_some());
        // User limits alone do not pace here: QuotaTracker enforces them
        // exactly (and operator reset must free dispatch immediately).
        let fresh = SmartRateLimiter::default();
        for i in 0..10 {
            fresh.record_success("p", "m", "a", 10, None, now + i);
        }
        assert_eq!(
            fresh.pacing_block_ms(
                "p", "m", "a", 10,
                |dim| (dim == Dimension::Rpm).then_some(10),
                now + 100,
            ),
            None
        );
    }

    #[test]
    fn hourly_window_squeezes_instead_of_pacing() {
        // Pedro's per-window policy: hour-and-longer windows are not
        // paced — dispatch squeezes until the provider 429s. Minute
        // windows still pace (see tight_interval_paces_below_lower_bound).
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        for i in 0..60u64 {
            limiter.record_success("p", "m", "a", 10, None, now + i * 61_000);
        }
        limiter.record_rate_limited(
            "p", "m", "a", 10,
            &signal(Some(Dimension::Rph)),
            now + 59 * 61_000 + 1_000,
        );
        // 57 successes spread over the next hour (one per minute, so the
        // minute window is never near its cap): 95% of the proven hourly
        // 60 would pace under the old policy; now it must not block.
        let later = now + 7_200_000;
        for i in 0..57u64 {
            limiter.record_success("p", "m", "a", 10, None, later + i * 61_000);
        }
        let interval = limiter.interval("p", "m", Dimension::Rph).unwrap();
        assert!(interval.tight() && interval.samples >= 3, "{interval:?}");
        assert_eq!(
            limiter.pacing_block_ms("p", "m", "a", 10, |_| None, later + 57 * 61_000),
            None,
            "hourly window must squeeze, not pace"
        );
        assert!(Dimension::Rpm.paced() && Dimension::Tpm.paced());
        assert!(!Dimension::Rph.paced() && !Dimension::Rpd.paced() && !Dimension::Rpw.paced());
    }

    #[test]
    fn tight_interval_paces_below_lower_bound() {
        let limiter = SmartRateLimiter::default();
        let now = 10_000_000;
        for i in 0..60 {
            limiter.record_success("p", "m", "a", 10, None, now + i);
        }
        limiter.record_rate_limited("p", "m", "a", 10, &signal(Some(Dimension::Rpm)), now + 100);
        // Next minute: 57 successes = 95% of proven 60; pacing blocks #58.
        let later = now + 120_000;
        for i in 0..57 {
            limiter.record_success("p", "m", "a", 10, None, later + i);
        }
        assert!(limiter
            .pacing_block_ms("p", "m", "a", 10, |_| None, later + 100)
            .is_some());
    }

    /// Synthetic provider: 60 RPM / 100k TPM per key, 20 keys, bursty
    /// load. Estimator + pacing + cooldown-aware selection must converge
    /// to an interval containing the truth and cut 429s vs naive
    /// round-robin that ignores cooldowns/pacing.
    #[test]
    fn simulation_converges_and_cuts_429s() {
        const KEYS: usize = 10;
        const RPM: u64 = 60;
        const TPM: u64 = 100_000;
        const TOKENS: u64 = 2_000;
        // 30 simulated minutes, 1500 requests/minute offered.
        let run = |smart: bool| -> (u64, u64, Option<Interval>, Option<Interval>) {
            let limiter = SmartRateLimiter::default();
            // Provider-side truth: per-key (minute bucket, count, tokens).
            let mut truth: HashMap<usize, (u64, u64, u64)> = HashMap::new();
            let mut cursor = 0usize;
            let (mut ok, mut refused) = (0u64, 0u64);
            for minute in 0..12u64 {
                for req in 0..900u64 {
                    let now = 100_000_000 + minute * 60_000 + req * 66;
                    // Selection: smart = skip cooling/paced, most headroom;
                    // naive = plain round-robin.
                    let chosen;
                    if smart {
                        let mut best: Option<(f64, usize)> = None;
                        for k in 0..KEYS {
                            let account = format!("k{k}");
                            if limiter.cooldown_remaining_ms("p", "m", &account, now) > 0 {
                                continue;
                            }
                            let (block, headroom) =
                                limiter.assess("p", "m", &account, TOKENS, |_| None, now);
                            if block.is_some() {
                                continue;
                            }
                            if best.is_none_or(|(score, _)| headroom > score) {
                                best = Some((headroom, k));
                            }
                        }
                        chosen = best.map(|(_, k)| k);
                    } else {
                        chosen = Some(cursor % KEYS);
                        cursor += 1;
                    }
                    let Some(k) = chosen else { continue };
                    let account = format!("k{k}");
                    let entry = truth.entry(k).or_insert((minute, 0, 0));
                    if entry.0 != minute {
                        *entry = (minute, 0, 0);
                    }
                    if entry.1 >= RPM || entry.2 + TOKENS > TPM {
                        refused += 1;
                        if smart {
                            // Provider attributes the binding dimension
                            // (x-ratelimit style); unattributed handling is
                            // covered by its own unit test.
                            limiter.record_rate_limited(
                                "p", "m", &account, TOKENS,
                                &signal(Some(Dimension::Tpm)), now,
                            );
                        }
                    } else {
                        entry.1 += 1;
                        entry.2 += TOKENS;
                        ok += 1;
                        if smart {
                            limiter.record_success("p", "m", &account, TOKENS, None, now);
                        }
                    }
                }
            }
            (
                ok,
                refused,
                limiter.interval("p", "m", Dimension::Rpm),
                limiter.interval("p", "m", Dimension::Tpm),
            )
        };
        let (naive_ok, naive_refused, _, _) = run(false);
        let (smart_ok, smart_refused, rpm, tpm) = run(true);
        eprintln!(
            "simulation: naive ok={naive_ok} 429={naive_refused}; smart ok={smart_ok} 429={smart_refused}; rpm={rpm:?} tpm={tpm:?}"
        );
        assert!(smart_refused < naive_refused / 4, "429s must drop sharply");
        assert!(smart_ok * 100 >= naive_ok * 93, "throughput within pacing margin");
        let rpm = rpm.expect("rpm interval learned");
        assert!(rpm.lower <= RPM, "rpm lower must not exceed truth: {rpm:?}");
        let tpm = tpm.expect("tpm interval learned");
        assert!(tpm.lower <= TPM && tpm.upper.is_some_and(|u| u >= TPM), "tpm interval must contain truth: {tpm:?}");
    }
    #[test]
    fn usage_survives_restart_and_pacing_stays_armed() {
        let dir = tempfile::tempdir().unwrap();
        let now = crate::router::quota::now_ms();
        {
            let limiter = SmartRateLimiter::new(Some(dir.path()));
            for i in 0..60 {
                limiter.record_success("p", "m", "a", 10, None, now + i);
            }
            limiter.record_rate_limited("p", "m", "a", 10, &signal(Some(Dimension::Rpm)), now + 100);
            // Clear cooldown via reset of another account scope is not
            // possible; instead age past it by using a second key whose
            // usage we then check after restart.
            for i in 0..57 {
                limiter.record_success("p", "m", "b", 10, None, now + i);
            }
            limiter.flush(now + 200);
        }
        let limiter = SmartRateLimiter::new(Some(dir.path()));
        // Key b's 57 requests this minute survived: pacing (95% of the
        // proven 60) still blocks, instead of a blind first window.
        assert!(limiter
            .pacing_block_ms("p", "m", "b", 10, |_| None, now + 300)
            .is_some());
        assert!(limiter.last_used_ms("p", "m", "b") >= now);
    }

    #[test]
    fn corrupt_learned_file_is_quarantined_and_fails_open() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), "{nope").unwrap();
        let limiter = SmartRateLimiter::new(Some(dir.path()));
        assert_eq!(limiter.cooldown_remaining_ms("p", "m", "a", 1), 0);
        assert!(!dir.path().join(FILE_NAME).exists());
        let quarantined = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains("corrupt"));
        assert!(quarantined);
    }
    #[test]
    fn snapshot_prefix_sums_match_brute_force_at_cap() {
        // G1: snapshot is prefix-sum + binary search; it must agree
        // with the old O(events) scan at every window edge, including
        // after front-pruning past the 20k cap.
        let limiter = SmartRateLimiter::new(None);
        let base = 1_700_000_000_000u64;
        for i in 0..25_000u64 {
            limiter.record_success("p", "m", "a", i % 97, None, base + i * 137_000);
        }
        let key = ("p".to_string(), "m".to_string(), "a".to_string());
        let inner = limiter.lock();
        assert_eq!(inner.usage[&key].len(), MAX_EVENTS_PER_KEY);
        for now in [
            base,
            base + 60_000,
            base + 25_000 * 137_000,
            base + 25_000 * 137_000 + 86_400_000,
            base + 40 * 86_400_000,
        ] {
            let snap = SmartRateLimiter::snapshot(&inner, &key, now);
            for dim in Dimension::all() {
                let brute: u64 = inner.usage[&key]
                    .iter()
                    .filter(|e| now.saturating_sub(e.at_ms) < dim.window_ms())
                    .map(|e| if dim.is_tokens() { e.tokens } else { e.count })
                    .sum();
                assert_eq!(snap[&dim], brute, "dim {dim:?} now {now}");
            }
        }
    }
}

#[cfg(test)]
mod roxy3_tests {
    use super::*;

    #[test]
    fn token_limit_header_is_learned() {
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        let signal = parse_signal(
            [
                ("x-ratelimit-limit-tokens", "1000"),
                ("x-ratelimit-remaining-tokens", "900"),
                ("x-ratelimit-limit-requests", "60"),
                ("x-ratelimit-remaining-requests", "59"),
            ],
            None,
            "",
            now,
        );
        limiter.record_success("p", "m", "a", 100, Some(&signal), now);
        let snap = limiter.snapshot_json(now);
        let dims = &snap["models"][0]["dimensions"];
        assert_eq!(dims["tpm"]["lower"], 1000, "{snap}");
        assert_eq!(dims["rpm"]["lower"], 60, "{snap}");
    }

    #[test]
    fn lying_minute_reset_cannot_brick_for_an_hour() {
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        let signal = parse_signal(
            [
                ("x-ratelimit-limit-requests", "1"),
                ("x-ratelimit-remaining-requests", "0"),
                ("x-ratelimit-reset-requests", "3600s"),
            ],
            None,
            "",
            now,
        );
        limiter.record_rate_limited("p", "m", "a", 10, &signal, now);
        let cooling = limiter.cooldown_remaining_ms("p", "m", "a", now);
        assert!(cooling <= 60_000, "minute bucket cooldown {cooling}ms exceeds its window");
        limiter.reset(Some("p"), None, now);
        assert_eq!(limiter.cooldown_remaining_ms("p", "m", "a", now), 0);
        assert!(limiter.snapshot_json(now)["models"].as_array().unwrap().is_empty());
    }


    #[test]
    fn truthful_429_does_not_pin_requests_limit_onto_tpm() {
        // rpm10/tpm1000, remaining not decremented, reset 3s: the 11th
        // request 429s. Attribution may guess tpm, but the stated
        // requests limit (10) must never become a TPM ceiling, and the
        // cooldown honours the stated 3s reset, not 120s.
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        let headers = [
            ("x-ratelimit-limit-requests", "10"),
            ("x-ratelimit-remaining-requests", "5"),
            ("x-ratelimit-reset-requests", "3s"),
            ("x-ratelimit-limit-tokens", "1000"),
            ("x-ratelimit-remaining-tokens", "500"),
            ("x-ratelimit-reset-tokens", "3s"),
        ];
        for i in 0..10 {
            let sig = parse_signal(headers, None, "", now + i);
            limiter.record_success("p", "m", "a", 100, Some(&sig), now + i);
        }
        let sig = parse_signal(headers, None, "", now + 100);
        let until = limiter.record_rate_limited("p", "m", "a", 100, &sig, now + 100);
        assert!(until <= now + 100 + 3_100, "cooldown until {until} ignores stated 3s reset");
        let tpm = limiter.interval("p", "m", Dimension::Tpm).unwrap();
        assert_ne!(tpm.upper, Some(10), "requests limit pinned onto tpm: {tpm:?}");
        assert_eq!(tpm.lower, 1000, "{tpm:?}");
    }

    #[test]
    fn corroborating_header_pins_arm_headroom_without_a_429() {
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        let headers = [
            ("x-ratelimit-limit-requests", "10"),
            ("x-ratelimit-remaining-requests", "9"),
            ("x-ratelimit-limit-tokens", "1000"),
            ("x-ratelimit-remaining-tokens", "900"),
        ];
        for i in 0..5 {
            let sig = parse_signal(headers, None, "", now + i);
            limiter.record_success("p", "m", "a", 100, Some(&sig), now + i);
        }
        let rpm = limiter.interval("p", "m", Dimension::Rpm).unwrap();
        assert!(rpm.samples >= 3, "corroborating pins not counted: {rpm:?}");
        let headroom = limiter.headroom("p", "m", "a", |_| None, now + 10);
        assert!(headroom < 0.6, "headroom {headroom} ignores header-exact limit");
    }

    #[test]
    fn alternating_lying_limits_cannot_lower_proven_floor() {
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        for (i, limit) in ["2", "3", "2", "3", "2", "3"].iter().enumerate() {
            let sig = parse_signal(
                [("x-ratelimit-limit-requests", *limit), ("x-ratelimit-remaining-requests", "1")],
                None, "", now + i as u64,
            );
            limiter.record_success("p", "m", "a", 10, Some(&sig), now + i as u64);
        }
        let rpm = limiter.interval("p", "m", Dimension::Rpm).unwrap();
        assert!(rpm.lower >= 3, "lying pin lowered floor: {rpm:?}");
        assert!(rpm.contradictions >= 1, "{rpm:?}");
    }

    #[test]
    fn observed_windows_contract_and_per_account_used() {
        let limiter = SmartRateLimiter::new(None);
        let now = 1_700_000_000_000;
        let sig = parse_signal(
            [("x-ratelimit-limit-requests", "10"), ("x-ratelimit-remaining-requests", "6")],
            None, "", now,
        );
        for i in 0..4 {
            limiter.record_success("p", "m", "a", 10, Some(&sig), now + i);
        }
        for i in 0..2 {
            limiter.record_success("p", "m", "b", 10, None, now + i);
        }
        let a = limiter.observed_windows_for_account("p", "a", now + 10);
        let rpm = a.iter().find(|w| w["name"] == "rpm").unwrap();
        assert_eq!(rpm["used"], 4, "{rpm}");
        assert_eq!(rpm["limit"], 10, "{rpm}");
        assert_eq!(rpm["limitUpper"], 10, "{rpm}");
        assert_eq!(rpm["learned"], true, "{rpm}");
        assert!(rpm["confidence"].is_number(), "{rpm}");
        // A dimension with only a usage floor: limit stays null.
        let rpd = a.iter().find(|w| w["name"] == "rpd").unwrap();
        assert!(rpd["limit"].is_null() && rpd["limitUpper"].is_null(), "{rpd}");
        assert_eq!(rpd["learned"], false, "{rpd}");
        let b = limiter.observed_windows_for_account("p", "b", now + 10);
        assert_eq!(b.iter().find(|w| w["name"] == "rpm").unwrap()["used"], 2);
    }

    #[test]
    fn duration_and_iso_parser_edges() {
        assert_eq!(parse_duration_ms("1d"), Some(86_400_000));
        assert_eq!(parse_duration_ms("1w"), Some(604_800_000));
        assert!(parse_iso8601_ms("2026-01-01T00:00:00z").is_some());
        assert!(parse_iso8601_ms("2026-13-01T00:00:00Z").is_none());
    }
}
