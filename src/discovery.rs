//! Free-provider **discovery**: pull third-party catalogs of AI providers that
//! cost nothing at the entry point and reduce them to *candidate* rows for an
//! operator to review.
//!
//! Discovery is deliberately read-only with respect to routing. A discovered
//! row is never auto-enabled and never auto-registered into the live registry;
//! it lands in `$DATA_DIR/discovered-providers.json` as a candidate until a
//! human turns it into a provider connection (see
//! `crate::server::providers_admin`).
//!
//! Two sources, one authority:
//!
//!  * **primary** — `mvalentsev/awesome-free-ai-coding` `index.json`, probe
//!    verified by that repository's CI (entry fields include `probe`,
//!    `last_verified`, `probe_failures`). Entries it lists in `watchlist` are
//!    providers it *checked and rejected* (unconfirmed inference source,
//!    data-licensing siblings, …); those are dropped.
//!  * **secondary** — `mnfst/awesome-free-llm-apis` `data.json`, a coarser
//!    roster used only to cross-check: a provider absent from the primary is
//!    imported from here at a lower confidence, never overriding a primary
//!    entry.
//!
//! Two things this module refuses to trust:
//!
//!  * a provider-level "free tier" marketing flag. Measured on the primary
//!    catalog: only a small fraction of the cards that advertise `freeTier`
//!    have any cost-0 model behind them. Free-ness is judged per model, so
//!    [`auto_free_eligible`] also requires a catalog `free_part` /
//!    a `:free` model id or an explicit no-account offering.
//!  * the upstream provider's identity. Where the catalog cannot name the
//!    operator, or a sibling domain licenses prompt/response data, the row is
//!    flagged [`Guard::unnamed_upstream`] and excluded from automatic routing
//!    (`100milionseek.top`, whose sibling `devseek.space` licenses data, is the
//!    catalog's own example).
//!
//! Verification also expires and paid verdicts stick: catalog verification is
//! only honoured inside [`VERIFICATION_TTL_MS`], a 401/402/403 probe verdict
//! excludes a candidate until a fresh probe replaces it (a catalog refresh
//! never upgrades it), and the primary watchlist is applied to rows from
//! both catalogs.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Primary catalog: the awesome-free-ai-coding `index.json`.
pub const PRIMARY_URL: &str =
    "https://mvalentsev.github.io/awesome-free-ai-coding/index.json";
/// Secondary catalog, cross-check only.
pub const SECONDARY_URL: &str =
    "https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/data.json";

/// How long a single-token probe verdict stays fresh.
pub const PROBE_TTL_MS: u128 = 7 * 24 * 60 * 60 * 1000;

/// How long a catalog verification stays fresh. Same bound as a probe
/// verdict: a catalog row verified longer ago than this no longer makes a
/// candidate eligible, however recently the catalog file itself was fetched.
pub const VERIFICATION_TTL_MS: u128 = PROBE_TTL_MS;

/// Clock-skew allowance for verification timestamps dated slightly ahead of
/// `now` (catalog dates are day-granular and may be in another timezone).
const VERIFICATION_FUTURE_SKEW_MS: u128 = 24 * 60 * 60 * 1000;

/// Is `at_ms` a verification timestamp still inside `ttl_ms` at `now_ms`?
/// Timestamps far in the future are not fresh either: a bogus future date
/// must not verify a candidate until that date plus the TTL.
fn timestamp_fresh(at_ms: u128, now_ms: u128, ttl_ms: u128) -> bool {
    at_ms <= now_ms.saturating_add(VERIFICATION_FUTURE_SKEW_MS)
        && now_ms <= at_ms.saturating_add(ttl_ms)
}

/// File the merged candidates are persisted to, under the data dir.
pub const DISCOVERED_FILE: &str = "discovered-providers.json";

// ── category ─────────────────────────────────────────────────────────────────

/// Three-value classification of *how* a candidate costs nothing at entry.
///
/// The mapping is conservative: when a catalog entry does not make its shape
/// explicit, it lands on [`Category::Apikey`] rather than being promoted to a
/// free bucket, because an over-eager "free" is what routes paid traffic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// Requires an account + API key, and the service is paid; the free part is
    /// a capped allowance on top (the catalog's `api-free-tier`, plus any
    /// card-required or trial entry).
    Apikey,
    /// Requires an account + API key on a paid service, but publishes a free
    /// allowance (an explicit per-model free column, a `:free` model id, or a
    /// documented free quota).
    FreeTier,
    /// No account and no API key at all (`no_account`, `api.auth == "none"`).
    Free,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Apikey => "apikey",
            Category::FreeTier => "free_tier",
            Category::Free => "free",
        }
    }

    /// Does this category ever admit automatic/free routing?
    pub fn auto_free_capable(self) -> bool {
        matches!(self, Category::FreeTier | Category::Free)
    }

    fn from_primary(e: &PrimaryEntry) -> Self {
        // An explicit no-account offering is the only unambiguous `Free`, and
        // `no_account` alone does not prove one: the API must corroborate it
        // by declaring that it needs no auth. A missing/other auth mode
        // (api-key, oauth, bearer, …) contradicts the flag, so the row falls
        // through to the allowance-based classification below.
        let auth_none = e
            .api
            .as_ref()
            .and_then(|a| a.auth.as_deref())
            .is_some_and(|auth| {
                matches!(
                    auth.trim().to_ascii_lowercase().as_str(),
                    "none" | "no-auth" | "no_auth" | "noauth" | "anonymous" | "public"
                )
            });
        if e.no_account && e.card_required != Some(true) && auth_none {
            return Category::Free;
        }
        // A card or a paid account is required → the free part is an allowance
        // at best; the catalog's own `api-free-tier` category means exactly
        // that, so those land on FreeTier. Everything else (trial, aggregator,
        // agent-cli with a key) stays on the safe side.
        if e.card_required == Some(true) {
            return Category::Apikey;
        }
        match e.category.as_deref() {
            Some("api-free-tier") => {
                if primary_publishes_free_allowance(e) {
                    Category::FreeTier
                } else {
                    Category::Apikey
                }
            }
            Some("aggregator") if primary_publishes_free_allowance(e) => Category::FreeTier,
            Some("agent-cli") if primary_publishes_free_allowance(e) => Category::FreeTier,
            _ => Category::Apikey,
        }
    }
}

/// Does the primary entry publish a concrete free allowance rather than a
/// vague one? A per-model free marker (`:free` ids, a `free_part` of
/// `"models"`), a positive entry-level `remaining_free`, or a positive quota
/// row count. Presence alone does not: `remaining_free: false`/`0`, a quota
/// amount of 0, and a model id merely containing the substring `free`
/// (`freedom-model`, `carefree`) are not a free allowance.
fn primary_publishes_free_allowance(e: &PrimaryEntry) -> bool {
    if e.free_part
        .as_deref()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("models"))
    {
        return true;
    }
    if e.remaining_free.as_ref().is_some_and(remaining_free_positive) {
        return true;
    }
    if let Some(api) = &e.api {
        if api.model_ids.iter().any(|id| model_id_marks_free(id)) {
            return true;
        }
    }
    e.quotas.iter().flatten().any(|q| {
        q.amount.is_some_and(|amount| amount > 0.0)
            && q.unit.as_deref().is_some_and(|unit| {
                matches!(
                    unit.trim().to_ascii_lowercase().as_str(),
                    "requests" | "tokens" | "neurons"
                )
            })
            && !q.state.as_deref().is_some_and(quota_state_inactive)
    })
}

/// A model id marks itself free only when `free` is a whole delimited
/// segment (`m:free`, `m-free`, `free-m`, `free`), not a substring of a
/// longer word.
fn model_id_marks_free(id: &str) -> bool {
    id.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|segment| segment.eq_ignore_ascii_case("free"))
}

/// Is a catalog `remaining_free` value an actual remaining allowance?
/// `false`, `0`, `"0"`, `"false"`, empty and exhausted/no-account states are
/// not; `true`, a positive number, or a descriptive non-empty string are.
fn remaining_free_positive(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().is_some_and(|v| v > 0.0),
        serde_json::Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            if s.is_empty()
                || matches!(
                    s.as_str(),
                    "false" | "no" | "none" | "null" | "exhausted" | "no_account"
                        | "no-account" | "unavailable"
                )
            {
                return false;
            }
            // A numeric string must be positive; descriptive prose counts.
            s.parse::<f64>().map_or(true, |v| v > 0.0)
        }
        serde_json::Value::Array(items) => items.iter().any(remaining_free_positive),
        serde_json::Value::Object(map) => {
            // A structured allowance is judged by its amount-like fields
            // when it has them (`{"amount": 0, "unit": "requests"}` is
            // exhausted, not free); otherwise any positive value counts.
            let mut saw_amount = false;
            for key in ["amount", "remaining", "value", "count", "quota", "free"] {
                if let Some(v) = map.get(key) {
                    saw_amount = true;
                    if remaining_free_positive(v) {
                        return true;
                    }
                }
            }
            !saw_amount && map.values().any(remaining_free_positive)
        }
        serde_json::Value::Null => false,
    }
}

/// Quota-row states that mean the allowance is not actually available.
fn quota_state_inactive(state: &str) -> bool {
    matches!(
        state.trim().to_ascii_lowercase().as_str(),
        "exhausted"
            | "inactive"
            | "expired"
            | "disabled"
            | "unavailable"
            | "no_account"
            | "no-account"
            | "none"
            | "false"
    )
}

// ── numeric quota fields ─────────────────────────────────────────────────────

/// The numeric quota surface parsed out of prose where it is parseable.
///
/// Every field is `Option`: catalogs publish prose ("50 requests/day; 20
/// requests/minute per account"), and where a number cannot be read out of it
/// the field stays `None` rather than being guessed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpm: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rpd: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpm: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tpd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monthly_token_budget: Option<u64>,
}

impl Quota {
    pub fn is_empty(&self) -> bool {
        self.rpm.is_none()
            && self.rpd.is_none()
            && self.tpm.is_none()
            && self.tpd.is_none()
            && self.monthly_token_budget.is_none()
    }
}

/// Pull the numbers out of a free-form limits string.
///
/// Recognises `<amount> requests/<period>`, `<amount> requests per <period>`,
/// `<amount> tokens/<period>` (with `k`/`m` multipliers and thousands
/// separators), and a `monthly`/`per month` token budget. The first match for
/// each field wins, so the tightest published row should be listed first.
pub fn parse_quota(prose: &str) -> Quota {
    let mut q = Quota::default();
    let norm = prose.to_ascii_lowercase().replace(',', "");

    q.rpm = request_pattern(&norm, &["requests/minute", "requests per minute", "rpm"]);
    q.rpd = request_pattern(&norm, &["requests/day", "requests per day", "rpd"]);

    q.tpm = token_pattern(&norm, &["tokens/minute", "tokens per minute", "tpm"]);
    q.tpd = token_pattern(&norm, &["tokens/day", "tokens per day", "tpd"]);

    q.monthly_token_budget = token_pattern(
        &norm,
        &["tokens/month", "tokens per month", "tokens monthly", "monthly tokens"],
    );
    q
}

fn request_pattern(text: &str, markers: &[&str]) -> Option<u32> {
    number_before(text, markers).map(|v| v.min(u32::MAX as u64) as u32)
}

fn token_pattern(text: &str, markers: &[&str]) -> Option<u64> {
    number_before(text, markers)
}

/// Find the first `marker` occurrence and read the number immediately before
/// it, applying `k`/`m`/`b` multipliers.
fn number_before(text: &str, markers: &[&str]) -> Option<u64> {
    let mut best: Option<(usize, u64)> = None;
    for marker in markers {
        let mut from = 0;
        while let Some(rel) = text[from..].find(marker) {
            let at = from + rel;
            if let Some(v) = number_before_at(text, at) {
                best = Some(match best {
                    Some((i, v0)) if i <= at => (i, v0),
                    _ => (at, v),
                });
                break;
            }
            from = at + marker.len();
        }
    }
    best.map(|(_, v)| v)
}

fn number_before_at(text: &str, at: usize) -> Option<u64> {
    let before = &text[..at];
    let tail = before.trim_end();
    // optional multiplier suffix directly attached ("8,000 tokens", "5m tokens")
    let (digits, mult) = split_multiplier(tail)?;
    let raw = digits;
    if raw.is_empty() {
        return None;
    }
    let n: u64 = raw.parse().ok()?;
    Some(n.saturating_mul(mult))
}

fn split_multiplier(tail: &str) -> Option<(String, u64)> {
    let t = tail.trim_end();
    let (body, mult) = if let Some(r) = t.strip_suffix('k') {
        (r, 1_000u64)
    } else if let Some(r) = t.strip_suffix('m') {
        (r, 1_000_000)
    } else if let Some(r) = t.strip_suffix('b') {
        (r, 1_000_000_000)
    } else {
        (t, 1)
    };
    // walk back over the numeric run (digits, spaces, a leading $ or ~)
    let chars: Vec<char> = body.chars().collect();
    let mut end = chars.len();
    while end > 0 && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && (chars[start - 1].is_ascii_digit() || chars[start - 1] == '.') {
        start -= 1;
    }
    if start == end {
        return None;
    }
    let digits: String = chars[start..end].iter().collect();
    let digits = digits.replace('.', "");
    Some((digits, mult))
}

// ── probe verdicts ───────────────────────────────────────────────────────────

/// Where a candidate's free-ness claim comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifiedBy {
    /// A live single-token probe returned 200 this cycle.
    Probe,
    /// The catalog asserts it (probe-verified by its own CI).
    Catalog,
    /// Nobody has checked; never route here automatically.
    Unverified,
}

/// Outcome of one single-token probe against a candidate's upstream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    /// 200 — the endpoint answered an unauthenticated/cheap request for free.
    Free,
    /// 401/402/403 — unauthenticated, paywalled, or the credential is
    /// invalid; excluded from auto/free routing.
    PaidOrInvalid,
    /// 429 — rate limited, tells us nothing about cost; retry later.
    UnknownRetry,
    /// 5xx / transport timeout — unknown; retry later.
    UnknownError,
}

impl ProbeVerdict {
    pub fn from_status(status: u16) -> Self {
        match status {
            200 => ProbeVerdict::Free,
            // 401 is a definitive "not free for this credential" answer, not
            // an unknown: the upstream demands auth we do not have.
            401..=403 => ProbeVerdict::PaidOrInvalid,
            429 => ProbeVerdict::UnknownRetry,
            _ => ProbeVerdict::UnknownError,
        }
    }

    /// Transport-level failure (timeout, connect error, DNS).
    pub fn transport_error() -> Self {
        ProbeVerdict::UnknownError
    }

    pub fn is_free(self) -> bool {
        matches!(self, ProbeVerdict::Free)
    }

    pub fn is_unknown(self) -> bool {
        matches!(self, ProbeVerdict::UnknownRetry | ProbeVerdict::UnknownError)
    }

    /// A definitive paid/invalid verdict. Sticky: it excludes the candidate
    /// until a fresh probe replaces it, whatever the catalog claims.
    pub fn is_excluding(self) -> bool {
        matches!(self, ProbeVerdict::PaidOrInvalid)
    }
}

// ── routing guard ────────────────────────────────────────────────────────────

/// Reasons a candidate is held back from automatic/free routing.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Guard {
    /// The upstream operator is unnamed in the catalog, so we cannot attribute
    /// or audit what answers.
    #[serde(default)]
    pub unnamed_upstream: bool,
    /// A sibling domain of this provider licenses prompt/response data, so the
    /// free pool's provenance is unconfirmed.
    #[serde(default)]
    pub sibling_data_licensing: bool,
    /// Watchlisted (checked and rejected) by the primary catalog.
    #[serde(default)]
    pub watchlisted: bool,
    /// The marketing "freeTier" flag is set but no cost-0 model is behind it.
    #[serde(default)]
    pub free_tier_marketing_only: bool,
}

impl Guard {
    pub fn blocked(&self) -> bool {
        self.unnamed_upstream
            || self.sibling_data_licensing
            || self.watchlisted
            || self.free_tier_marketing_only
    }

    pub fn reasons(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.unnamed_upstream {
            out.push("unnamed_upstream");
        }
        if self.sibling_data_licensing {
            out.push("sibling_data_licensing");
        }
        if self.watchlisted {
            out.push("watchlisted");
        }
        if self.free_tier_marketing_only {
            out.push("free_tier_marketing_only");
        }
        out
    }
}

// ── candidate ────────────────────────────────────────────────────────────────

/// One discovered provider, held as a **candidate**. Never enabled, never
/// registered — the operator reviews it and, if they want it, creates a
/// provider connection themselves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    /// Stable id: the primary catalog's `id`, else a slug of the secondary's
    /// provider name.
    pub id: String,
    pub name: String,
    pub category: Category,
    /// Provider site (the human-facing page), not the API base.
    pub url: Option<String>,
    /// API base URL, when the catalog publishes one.
    pub api_base_url: Option<String>,
    /// Where an API key is minted, when it is.
    pub key_url: Option<String>,
    /// Does the upstream require a payment card to use the free part?
    pub card_required: bool,
    /// Short prose of what is on offer.
    pub offering: Option<String>,
    /// Long-form published limits (verbatim).
    pub limits: Option<String>,
    /// Numbers parsed out of `limits` / quota rows; `None` where unparseable.
    pub quota: Quota,
    /// Whether the catalog reports the upstream trains on prompt/response data.
    pub trains_on_data: Option<bool>,
    /// Model families/ids the catalog lists behind the free part.
    pub models: Vec<String>,
    /// Source URLs backing the entry.
    pub sources: Vec<String>,
    /// Which catalog supplied the row.
    pub source: Source,
    /// The primary catalog's own probe metadata, when present.
    pub catalog_verified_at: Option<String>,
    pub catalog_probe: Option<CatalogProbe>,
    /// Where *we* last checked this candidate, and how.
    pub verified_at_ms: Option<u128>,
    pub verified_by: VerifiedBy,
    pub last_probe: Option<ProbeRecord>,
    pub guard: Guard,
    /// Candidates only: always false here. A hand-created connection is the
    /// only thing that turns a candidate into a routable provider.
    pub enabled: bool,
}

/// Which catalog a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Primary,
    Secondary,
}

/// The primary catalog's probe recipe for an entry.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogProbe {
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub free_marker: Option<String>,
    #[serde(default)]
    pub require_zero_price: Option<bool>,
}

/// The persisted result of our own single-token probe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRecord {
    pub verdict: ProbeVerdict,
    pub status: Option<u16>,
    pub at_ms: u128,
    /// The (hashed) key the probe used, so verdicts cache per (provider, key).
    pub key_fingerprint: Option<String>,
    pub detail: Option<String>,
}

impl ProbeRecord {
    pub fn fresh(&self, now_ms: u128) -> bool {
        timestamp_fresh(self.at_ms, now_ms, PROBE_TTL_MS)
    }
}

/// Parse a catalog verification date (`YYYY-MM-DD`, optionally followed by a
/// `T`/space-separated `HH:MM[:SS]` time) to epoch milliseconds. Anything
/// else is unparseable and therefore not a verification we can age-check.
fn catalog_verified_ms(value: &str) -> Option<u128> {
    let value = value.trim();
    let (date, time) = match value.split_once(['T', ' ']) {
        Some((d, t)) => (d, Some(t)),
        None => (value, None),
    };
    let mut parts = date.split(['-', '/']);
    let year: i64 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let day: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1970..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if leap => 29,
        _ => 28,
    };
    if day == 0 || day > days_in_month {
        return None;
    }
    // Days since the epoch (civil-from-days inverse, Howard Hinnant's
    // algorithm), avoiding a date dependency for one field.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if month > 2 { month - 3 } else { month + 9 } as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    if days < 0 {
        return None;
    }
    let mut ms = days as u128 * 24 * 60 * 60 * 1000;
    if let Some(time) = time {
        // Trailing zone designators are ignored: the resulting error is
        // under a day and the freshness window already allows a day of skew.
        let time = time.trim().trim_end_matches(['Z', 'z']);
        let mut tparts = time.split(':');
        let hour: u128 = tparts.next()?.parse().ok()?;
        let minute: u128 = tparts.next().unwrap_or("0").parse().ok()?;
        let second: u128 = tparts
            .next()
            .unwrap_or("0")
            .split(['.', '+', '-'])
            .next()?
            .parse()
            .ok()?;
        if hour > 23 || minute > 59 || second > 60 {
            return None;
        }
        ms += ((hour * 60 + minute) * 60 + second) * 1000;
    }
    Some(ms)
}

/// Is the candidate's catalog verification still inside the TTL? At least
/// one verification timestamp must be present and fresh, and every present
/// timestamp must be fresh: re-fetching the catalog refreshes
/// `verified_at_ms`, so a stale `catalog_verified_at` still expires the row.
fn catalog_verification_fresh(c: &Candidate, now_ms: u128) -> bool {
    let fetched_fresh = c
        .verified_at_ms
        .map(|at| timestamp_fresh(at, now_ms, VERIFICATION_TTL_MS));
    let catalog_fresh = c.catalog_verified_at.as_deref().map(|value| {
        catalog_verified_ms(value)
            .is_some_and(|at| timestamp_fresh(at, now_ms, VERIFICATION_TTL_MS))
    });
    matches!(
        (fetched_fresh, catalog_fresh),
        (Some(true), Some(true)) | (Some(true), None) | (None, Some(true))
    )
}

/// Is this candidate ever allowed into automatic / free routing?
///
/// The rule is a conjunction and every clause is load-bearing:
///
///  * the category must be [`Category::FreeTier`] or [`Category::Free`] — an
///    [`Category::Apikey`] candidate is a paid service with an allowance, and
///    routing a paid endpoint for free is the failure this subsystem exists to
///    prevent;
///  * the guard must be clear (named upstream, no data-licensing sibling, not
///    watchlisted, not marketing-only free);
///  * the free-ness claim must be **verified** — either by our own probe
///    returning 200 within the TTL, or by the catalog (whose CI probe-verifies
///    its entries) within the same TTL. [`VerifiedBy::Unverified`] is never
///    routable, and expired verification of either kind is not verification;
///  * no paid/invalid probe verdict may be outstanding. A 401/402/403 verdict
///    is sticky: catalog verification never upgrades it back to eligible,
///    however fresh the catalog row is and however old the verdict gets.
///    Only a fresh probe replacing `last_probe` can clear it.
pub fn auto_free_eligible(c: &Candidate, now_ms: u128) -> bool {
    if !c.category.auto_free_capable() {
        return false;
    }
    if c.guard.blocked() {
        return false;
    }
    if c.last_probe
        .as_ref()
        .is_some_and(|p| p.verdict.is_excluding())
    {
        return false;
    }
    match c.verified_by {
        VerifiedBy::Probe => c
            .last_probe
            .as_ref()
            .is_some_and(|p| p.verdict.is_free() && p.fresh(now_ms)),
        VerifiedBy::Catalog => catalog_verification_fresh(c, now_ms),
        VerifiedBy::Unverified => false,
    }
}

/// Record a fresh probe verdict on a candidate.
///
/// A definitive verdict (free or paid/invalid) replaces whatever came before
/// — that is the only way a sticky paid verdict clears. An unknown verdict
/// (429/5xx/transport) proves nothing, so it must not erase a still-fresh
/// free verdict or a sticky paid one; otherwise it is recorded and the
/// candidate's verification becomes the probe's.
pub fn apply_probe_record(c: &mut Candidate, record: ProbeRecord, now_ms: u128) {
    if record.verdict.is_unknown() {
        let prior_stands = c.last_probe.as_ref().is_some_and(|p| {
            p.verdict.is_excluding() || (p.verdict.is_free() && p.fresh(now_ms))
        });
        if prior_stands {
            return;
        }
    }
    c.verified_at_ms = Some(record.at_ms);
    c.verified_by = VerifiedBy::Probe;
    c.last_probe = Some(record);
}

/// Re-apply a probe verdict cached from a previous candidate file onto a
/// freshly merged candidate.
///
/// A paid/invalid verdict is sticky across catalog refreshes: it keeps the
/// candidate probe-verified (and therefore ineligible) until a fresh probe
/// replaces it, even after the verdict itself ages past the probe TTL. A
/// fresh free/unknown verdict likewise stands over the catalog claim; an
/// expired free/unknown verdict leaves the merged catalog verification to
/// speak for itself.
fn apply_cached_probe(c: &mut Candidate, record: ProbeRecord, now_ms: u128) {
    let stands = record.verdict.is_excluding() || record.fresh(now_ms);
    if stands {
        c.verified_at_ms = Some(record.at_ms);
        c.verified_by = VerifiedBy::Probe;
    }
    c.last_probe = Some(record);
}

/// Candidates that may be shown to the operator as auto/free capable.
pub fn auto_free_candidates<'a>(candidates: &'a [Candidate], now_ms: u128) -> Vec<&'a Candidate> {
    candidates
        .iter()
        .filter(|c| auto_free_eligible(c, now_ms))
        .collect()
}

// ── merge + persist ──────────────────────────────────────────────────────────

/// Is a row watchlisted by name or by any of its (already normalised)
/// domains? Name matching is case-insensitive; a domain matches a watchlist
/// domain when it is that domain or a subdomain of it (`api.watched.example`
/// is still `watched.example`'s operator).
fn is_watchlisted(
    watch_domains: &BTreeSet<String>,
    watch_names: &BTreeSet<String>,
    name: &str,
    domains: &[String],
) -> bool {
    if watch_names.contains(&name.trim().to_ascii_lowercase()) {
        return true;
    }
    domains.iter().any(|domain| {
        !domain.is_empty()
            && watch_domains.iter().any(|watch| {
                domain == watch
                    || domain
                        .strip_suffix(watch.as_str())
                        .is_some_and(|prefix| prefix.ends_with('.'))
            })
    })
}

/// Merge a freshly fetched primary catalog and an optional secondary into the
/// candidate list, preserving probe verdicts already cached for surviving ids.
///
/// The primary is the authority: its entries win, its `watchlist` is dropped,
/// and the secondary only contributes rows absent from the primary (keyed by
/// name/domain).
pub fn merge(primary: &PrimaryIndex, secondary: Option<&SecondaryIndex>) -> Vec<Candidate> {
    let now = now_ms();
    let watch_domains = primary.watchlist_domains();
    let watch_names = primary.watchlist_names();

    let mut out: Vec<Candidate> = Vec::new();
    let mut seen_ids: BTreeSet<String> = BTreeSet::new();
    let mut seen_domains: BTreeSet<String> = BTreeSet::new();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    for entry in &primary.entries {
        if entry.archived.unwrap_or(false) {
            continue;
        }
        if entry.retired_on.is_some() {
            continue;
        }
        // Watchlist matching is case-insensitive and covers every host the
        // row publishes (site, API base, key page), not just the site URL:
        // a rejected provider must not re-enter under a different front door.
        let domains = [
            domain_of(entry.url.as_deref().unwrap_or("")),
            domain_of(
                entry
                    .api
                    .as_ref()
                    .and_then(|a| a.base_url.as_deref())
                    .unwrap_or(""),
            ),
            domain_of(
                entry
                    .api
                    .as_ref()
                    .and_then(|a| a.key_url.as_deref())
                    .unwrap_or(""),
            ),
        ];
        if is_watchlisted(&watch_domains, &watch_names, &entry.name, &domains) {
            continue;
        }
        seen_ids.insert(entry.id.clone());
        for domain in domains {
            if !domain.is_empty() {
                seen_domains.insert(domain);
            }
        }
        seen_names.insert(entry.name.trim().to_ascii_lowercase());

        out.push(primary_candidate(entry, &watch_domains, now));
    }

    if let Some(sec) = secondary {
        for p in &sec.providers {
            let name_key = p.name.trim().to_ascii_lowercase();
            let domain = domain_of(&p.url);
            let api_domain = domain_of(&p.base_url);
            // The secondary is cross-check only, but a watchlisted provider
            // absent from the primary entries must not slip in through it.
            if is_watchlisted(
                &watch_domains,
                &watch_names,
                &p.name,
                &[domain.clone(), api_domain.clone()],
            ) {
                continue;
            }
            let known = seen_names.contains(&name_key)
                || seen_domains.contains(&domain)
                || seen_domains.contains(&api_domain);
            if known {
                continue;
            }
            seen_names.insert(name_key);
            seen_domains.insert(domain);
            if !api_domain.is_empty() {
                seen_domains.insert(api_domain);
            }
            out.push(secondary_candidate(p));
        }
    }

    out
}

fn primary_candidate(e: &PrimaryEntry, watch_domains: &BTreeSet<String>, now: u128) -> Candidate {
    let api = e.api.as_ref();
    let mut prose = e.limits.as_ref().map(|l| parse_quota(l)).unwrap_or_default();
    // A structured quota row is a better source than prose where both exist,
    // but only fills a slot the prose left empty.
    for q in e.quotas.iter().flatten() {
        let Some(amount) = q.amount else { continue };
        if amount <= 0.0 {
            continue;
        }
        let unit = q.unit.as_deref().unwrap_or("");
        let period = q.period.as_deref().unwrap_or("");
        let is_requests = unit == "requests";
        let n = amount as u64;
        if is_requests {
            let slot = match period {
                "minute" => &mut prose.rpm,
                "day" => &mut prose.rpd,
                _ => continue,
            };
            slot.get_or_insert(n.min(u32::MAX as u64) as u32);
        } else if unit == "tokens" {
            let slot = match period {
                "minute" => &mut prose.tpm,
                "day" => &mut prose.tpd,
                "month" => &mut prose.monthly_token_budget,
                _ => continue,
            };
            slot.get_or_insert(n);
        }
    }

    let models = e
        .api
        .as_ref()
        .map(|a| a.model_ids.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| e.models.iter().map(|m| m.family.clone()).collect());

    // Guard. The catalog's own watchlist already drops the checked-and-rejected
    // providers, so these flags are the belt-and-suspenders that keep a row
    // that *survived* the drop out of automatic routing.
    //
    // `unnamed_upstream`: we cannot attribute who answers. Detected narrowly —
    // no operator-identifying URL at all (no site, no API base, no key page).
    // Deliberately not a substring scan of the offering: the catalog uses
    // "unconfirmed"/"unnamed" in benign contexts too (`llm7`: "the free
    // allowance is unconfirmed"), and over-flagging would hide good candidates.
    let unnamed = e.url.as_deref().unwrap_or("").trim().is_empty()
        && api.and_then(|a| a.base_url.as_deref()).unwrap_or("").trim().is_empty();
    // `sibling_data_licensing`: a *different* host sharing this row's
    // registrable domain is watchlisted for licensing prompt/response data
    // (the catalog's own case: a provider group whose sibling service licenses
    // data). Registrable comparison, so `api.x.example` vs `x.example` matches
    // while two unrelated `.example` domains do not. A row whose own domain is
    // watchlisted never reaches here — `merge` drops it.
    let domain = domain_of(e.url.as_deref().unwrap_or(""));
    let sibling_flagged = !domain.is_empty()
        && watch_domains
            .iter()
            .any(|w| w != &domain && shares_registrable_suffix(w, &domain));
    // `free_tier_marketing_only`: the catalog advertises a free offering, but
    // no cost-0 model could be confirmed behind it, so the row is held at
    // Apikey. Recorded so the operator sees *why* it is not in the free set
    // (auto/free rejects Apikey by category regardless).
    let category = Category::from_primary(e);
    let advertises_free = matches!(
        e.category.as_deref(),
        Some("api-free-tier") | Some("aggregator") | Some("agent-cli") | Some("trial")
    ) || e.remaining_free.as_ref().is_some_and(remaining_free_positive);
    let marketing_only = advertises_free && category == Category::Apikey;

    let guard = Guard {
        unnamed_upstream: unnamed,
        sibling_data_licensing: sibling_flagged,
        watchlisted: false, // watchlisted rows never reach here
        free_tier_marketing_only: marketing_only,
    };

    // Catalog verification expires: a `last_verified` date outside the TTL
    // (or one we cannot parse and therefore cannot age-check) is not a
    // verification, however recently this catalog file was fetched.
    let verified_by = if e
        .last_verified
        .as_deref()
        .and_then(catalog_verified_ms)
        .is_some_and(|at| timestamp_fresh(at, now, VERIFICATION_TTL_MS))
    {
        VerifiedBy::Catalog
    } else {
        VerifiedBy::Unverified
    };

    Candidate {
        id: e.id.clone(),
        name: e.name.clone(),
        category: Category::from_primary(e),
        url: e.url.clone(),
        api_base_url: api.and_then(|a| a.base_url.clone()),
        key_url: api.and_then(|a| a.key_url.clone()),
        card_required: e.card_required.unwrap_or(false),
        offering: e.offering.clone(),
        limits: e.limits.clone(),
        quota: prose,
        trains_on_data: e.data_use.as_ref().map(|d| d.trains == "yes"),
        models,
        sources: e.source_urls.clone().unwrap_or_default(),
        source: Source::Primary,
        catalog_verified_at: e.last_verified.clone(),
        catalog_probe: e.probe.as_ref().map(|p| CatalogProbe {
            kind: p.r#type.clone(),
            endpoint: p.endpoint.clone(),
            free_marker: p.free_marker.clone(),
            require_zero_price: p.require_zero_price,
        }),
        verified_at_ms: None,
        verified_by,
        last_probe: None,
        guard,
        enabled: false,
    }
    .with_now(now)
}

fn secondary_candidate(p: &SecondaryProvider) -> Candidate {
    // The secondary publishes no probe metadata and no verified date we trust,
    // so its rows are always Unverified.
    let quota = parse_quota(&p.description);
    Candidate {
        id: slug(&p.name),
        name: p.name.clone(),
        category: Category::Apikey, // unknown shape → the safe bucket
        url: Some(p.url.clone()).filter(|u| !u.trim().is_empty()),
        api_base_url: Some(p.base_url.clone()).filter(|u| !u.trim().is_empty()),
        key_url: None,
        card_required: p.description.contains("card"),
        offering: Some(p.description.clone()),
        limits: Some(p.description.clone()),
        quota,
        trains_on_data: None,
        models: p.models.iter().filter_map(|m| m.id.clone()).collect(),
        sources: vec![SECONDARY_URL.to_string()],
        source: Source::Secondary,
        catalog_verified_at: None,
        catalog_probe: None,
        verified_at_ms: None,
        verified_by: VerifiedBy::Unverified,
        last_probe: None,
        guard: Guard::default(),
        enabled: false,
    }
}

impl Candidate {
    fn with_now(mut self, now: u128) -> Self {
        if self.verified_by == VerifiedBy::Unverified {
            self.verified_at_ms = None;
        } else {
            self.verified_at_ms = Some(now);
        }
        self
    }
}

/// Persist candidates to `<data_dir>/discovered-providers.json`.
pub fn persist(data_dir: &std::path::Path, candidates: &[Candidate]) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = data_dir.join(DISCOVERED_FILE);
    let tmp = path.with_extension("tmp");
    let body = serde_json::to_string_pretty(candidates).unwrap_or_else(|_| "[]".to_string());
    std::fs::write(&tmp, body)?;
    std::fs::rename(&tmp, &path)
}

/// Load previously persisted candidates, if any.
pub fn load(data_dir: &std::path::Path) -> Vec<Candidate> {
    let path = data_dir.join(DISCOVERED_FILE);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Fetch the primary catalog and refresh the candidate file in `data_dir`.
///
/// Network failures are reported, not silently swallowed: the caller decides
/// whether a stale candidate file is acceptable (it usually is).
pub async fn refresh(data_dir: &std::path::Path) -> Result<Vec<Candidate>, String> {
    let client = reqwest::Client::builder()
            .no_proxy()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(crate::server::providers_admin::public_redirect_policy())
        .build()
        .map_err(|e| e.to_string())?;
    let primary_response = client
        .get(PRIMARY_URL)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("primary catalog: {e}"))?;
    let primary_text = crate::upstream::executor::read_response_text_capped(
        primary_response,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await
    .map_err(|e| format!("primary catalog: {e}"))?;
    let primary: PrimaryIndex = serde_json::from_str(&primary_text)
        .map_err(|e| format!("primary catalog parse: {e}"))?;

    let secondary: Option<SecondaryIndex> = match client.get(SECONDARY_URL).send().await {
        Ok(r) => match r.error_for_status() {
            Ok(resp) => crate::upstream::executor::read_response_text_capped(
                resp,
                crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
            )
            .await
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok()),
            Err(_) => None,
        },
        Err(_) => None,
    };

    let mut candidates = merge(&primary, secondary.as_ref());
    // Re-apply any cached probe verdicts for ids that survived the merge.
    let previous = load(data_dir);
    if !previous.is_empty() {
        let prior: BTreeMap<String, ProbeRecord> = previous
            .iter()
            .filter_map(|c| c.last_probe.clone().map(|p| (c.id.clone(), p)))
            .collect();
        let now = now_ms();
        for c in &mut candidates {
            if let Some(record) = prior.get(&c.id) {
                // A cached paid verdict must survive the refresh as an
                // exclusion, not be upgraded by the fresh catalog row.
                apply_cached_probe(c, record.clone(), now);
            }
        }
    }
    persist(data_dir, &candidates).map_err(|e| e.to_string())?;
    Ok(candidates)
}

// ── primary schema (tolerant) ────────────────────────────────────────────────

/// Tolerant view of the primary `index.json`. Every optional field is
/// `Option`/defaulted because the catalog adds keys between generations.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryIndex {
    #[serde(default)]
    pub generated: Option<String>,
    #[serde(default)]
    pub entries: Vec<PrimaryEntry>,
    #[serde(default)]
    pub models: Vec<PrimaryModel>,
    #[serde(default)]
    pub watchlist: Vec<WatchEntry>,
    /// Anything else the catalog ships (`feed`, `countries`, …) is accepted and
    /// ignored.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl PrimaryIndex {
    pub fn watchlist_domains(&self) -> BTreeSet<String> {
        // Normalise through `domain_of` so a watchlist entry written as a
        // URL, with a port, userinfo, trailing dot, or upper case still
        // matches the normalised domains of catalog rows.
        self.watchlist
            .iter()
            .flat_map(|w| w.domains.iter().map(|d| domain_of(d)))
            .filter(|d| !d.is_empty())
            .collect()
    }

    pub fn watchlist_names(&self) -> BTreeSet<String> {
        self.watchlist
            .iter()
            .flat_map(|w| w.name.iter().map(|n| n.trim().to_ascii_lowercase()))
            .filter(|n| !n.is_empty())
            .collect()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryEntry {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub source_urls: Option<Vec<String>>,
    #[serde(default)]
    pub card_required: Option<bool>,
    #[serde(default)]
    pub offering: Option<String>,
    #[serde(default)]
    pub limits: Option<String>,
    #[serde(default)]
    pub quotas: Option<Vec<PrimaryQuota>>,
    #[serde(default)]
    pub free_part: Option<String>,
    #[serde(default)]
    pub remaining_free: Option<serde_json::Value>,
    #[serde(default)]
    pub models: Vec<PrimaryModelRef>,
    #[serde(default)]
    pub api: Option<PrimaryApi>,
    #[serde(default)]
    pub data_use: Option<DataUse>,
    #[serde(default)]
    pub no_account: bool,
    #[serde(default)]
    pub probe: Option<PrimaryProbe>,
    #[serde(default)]
    pub first_seen: Option<String>,
    #[serde(default)]
    pub last_verified: Option<String>,
    #[serde(default)]
    pub archived: Option<bool>,
    #[serde(default)]
    pub retired_on: Option<String>,
    #[serde(default)]
    pub provisional: Option<bool>,
    #[serde(default)]
    pub delisted: Option<serde_json::Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryQuota {
    #[serde(default)]
    pub amount: Option<f64>,
    #[serde(default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub period: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryApi {
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub key_url: Option<String>,
    #[serde(default, alias = "anthropic_base_url")]
    pub anthropic_base_url: Option<String>,
    #[serde(default)]
    pub auth: Option<String>,
    #[serde(default)]
    pub openai_compatible: Option<bool>,
    #[serde(default)]
    pub model_ids: Vec<String>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryModelRef {
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub aa_model: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryModel {
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub rows: Vec<String>,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub page: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PrimaryProbe {
    #[serde(default, rename = "type")]
    pub r#type: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub free_marker: Option<String>,
    #[serde(default)]
    pub require_zero_price: Option<bool>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DataUse {
    /// `yes` / `no` / `opt-out` — treated as a tri-state, only `yes` is true.
    #[serde(default)]
    pub trains: String,
    #[serde(default)]
    pub quote: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct WatchEntry {
    #[serde(default)]
    pub domains: Vec<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub checked_on: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

// ── secondary schema (tolerant) ──────────────────────────────────────────────

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SecondaryIndex {
    // The secondary catalog is camelCase (`baseUrl`, `lastUpdated`, …);
    // without these aliases those fields silently land in `extra` and the
    // API domain is never seen by dedupe or watchlist matching.
    #[serde(default, alias = "lastUpdated")]
    pub last_updated: Option<String>,
    #[serde(default)]
    pub providers: Vec<SecondaryProvider>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SecondaryProvider {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub country: Option<String>,
    #[serde(default)]
    pub flag: Option<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default, alias = "baseUrl")]
    pub base_url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, alias = "footnoteRef")]
    pub footnote_ref: Option<serde_json::Value>,
    #[serde(default)]
    pub models: Vec<SecondaryModel>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SecondaryModel {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default, alias = "maxOutput")]
    pub max_output: Option<String>,
    #[serde(default, alias = "rateLimit")]
    pub rate_limit: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

// ── single-token probe ───────────────────────────────────────────────────────

/// Fingerprint a probe key without storing it. Verdicts cache per
/// (provider, key), so rotating a key invalidates the cached verdict.
pub fn key_fingerprint(provider: &str, key: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(provider.as_bytes());
    h.update(b"\0");
    h.update(key.unwrap_or("").as_bytes());
    let out = h.finalize();
    out.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// One single-token probe: send the smallest request the upstream accepts and
/// read the status.
///
///  * `200` → [`ProbeVerdict::Free`] (verified, cache 7 days)
///  * `401`/`402`/`403` → [`ProbeVerdict::PaidOrInvalid`] (excluded from auto/free)
///  * `429` → [`ProbeVerdict::UnknownRetry`]
///  * `5xx` / timeout / transport error → [`ProbeVerdict::UnknownError`]
pub async fn probe_once(
    client: &reqwest::Client,
    endpoint: &str,
    key: Option<&str>,
    model: &str,
) -> ProbeRecord {
    let at = now_ms();
    let fingerprint = Some(key_fingerprint(endpoint, key));
    let url = chat_url(endpoint);
    let body = serde_json::json!({
        "model": model,
        "max_tokens": 1,
        "messages": [{"role": "user", "content": "hi"}],
    });
    let mut req = client
        .post(&url)
        .timeout(std::time::Duration::from_secs(15))
        .json(&body);
    if let Some(k) = key.filter(|k| crate::config::is_usable_api_key(k)) {
        req = req.bearer_auth(k.trim());
    }
    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            ProbeRecord {
                verdict: ProbeVerdict::from_status(status),
                status: Some(status),
                at_ms: at,
                key_fingerprint: fingerprint,
                detail: None,
            }
        }
        Err(e) => ProbeRecord {
            verdict: ProbeVerdict::transport_error(),
            status: e.status().map(|s| s.as_u16()),
            at_ms: at,
            key_fingerprint: fingerprint,
            detail: Some(e.to_string()),
        },
    }
}

fn chat_url(endpoint: &str) -> String {
    let e = endpoint.trim_end_matches('/');
    if e.ends_with("/chat/completions") {
        return e.to_string();
    }
    if e.ends_with("/v1") {
        return format!("{e}/chat/completions");
    }
    if e.ends_with("/models") {
        let root = e.trim_end_matches("/models");
        return format!("{root}/chat/completions");
    }
    format!("{e}/v1/chat/completions")
}

/// A cached probe verdict for `(provider, key)` that is still inside the TTL.
pub fn cached_verdict<'a>(
    candidate: &'a Candidate,
    key: Option<&str>,
    now_ms: u128,
) -> Option<&'a ProbeRecord> {
    let record = candidate.last_probe.as_ref()?;
    let fp = key_fingerprint(&candidate.id, key);
    if record.key_fingerprint.as_deref() != Some(fp.as_str()) {
        return None;
    }
    if !record.fresh(now_ms) {
        return None;
    }
    Some(record)
}

// ── helpers ──────────────────────────────────────────────────────────────────

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Registrable domain (last two labels) so `api.x.example` and `x.example`
/// compare equal.
pub fn registrable(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    let h = h.trim_start_matches("www.");
    let mut labels: Vec<&str> = h.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() <= 2 {
        return labels.join(".");
    }
    // keep the last two labels; country-code second-levels (`.co.uk`) keep 3
    let cc = matches!(
        labels.last().copied().unwrap_or(""),
        "uk" | "au" | "cn" | "jp" | "in" | "br" | "ru" | "tr" | "id" | "vn"
    );
    let keep = if cc { 3 } else { 2 };
    let n = labels.len();
    labels = labels.split_off(n.saturating_sub(keep));
    labels.join(".")
}

/// Do two hosts share a registrable suffix (`100milionseek.top` vs
/// `devseek.space` → false; `api.x.example` vs `x.example` → true)?
pub fn shares_registrable_suffix(a: &str, b: &str) -> bool {
    let a = registrable(a);
    let b = registrable(b);
    !a.is_empty() && a == b
}

/// Normalised host of a URL (or bare host): scheme, userinfo, port, path,
/// query, fragment, a leading `*.`/`.` and trailing dots are stripped, and
/// the result is lower-cased. Watchlist matching compares these forms, so
/// `https://user:pass@Watched.Example.:8443/x` and `watched.example` agree.
fn domain_of(url: &str) -> String {
    let rest = url.trim();
    let rest = rest.split_once("://").map(|(_, r)| r).unwrap_or(rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // Userinfo ends at the last '@'; what precedes it (possibly containing a
    // ':' password separator) is not part of the host.
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: the host runs to the closing bracket, port after it.
        rest.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    host.trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if c == ' ' || c == '-' || c == '_' || c == '.' {
            if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        }
    }
    out.trim_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: &str) -> PrimaryEntry {
        serde_json::from_str(json).expect("entry parse")
    }

    #[test]
    fn tolerant_primary_index_ignores_unknown_keys() {
        let idx: PrimaryIndex = serde_json::from_str(
            r#"{
              "generated": "2026-12-06",
              "feed": {"whatever": 1},
              "entries": [{"id": "x", "name": "X", "surprise": {"a": 1}}],
              "watchlist": []
            }"#,
        )
        .unwrap();
        assert_eq!(idx.entries.len(), 1);
        assert_eq!(idx.entries[0].id, "x");
        assert_eq!(idx.generated.as_deref(), Some("2026-12-06"));
    }

    #[test]
    fn no_account_maps_to_free_and_keyed_trial_to_apikey() {
        let free = entry(r#"{"id":"p","name":"P","no_account":true,"card_required":false,
            "api":{"auth":"none","openai_compatible":true,"model_ids":["m"]},
            "category":"api-free-tier"}"#);
        assert_eq!(Category::from_primary(&free), Category::Free);

        let card = entry(r#"{"id":"q","name":"Q","no_account":true,"card_required":true,
            "api":{"auth":"none","openai_compatible":true,"model_ids":["m"]},
            "category":"api-free-tier"}"#);
        assert_eq!(Category::from_primary(&card), Category::Apikey);

        let trial = entry(r#"{"id":"r","name":"R","category":"trial","limits":"50 requests/day"}"#);
        assert_eq!(Category::from_primary(&trial), Category::Apikey);
    }

    #[test]
    fn api_free_tier_with_a_free_marker_is_free_tier() {
        let e = entry(r#"{"id":"o","name":"O","category":"api-free-tier","free_part":"models",
            "api":{"auth":"api-key","openai_compatible":true,"model_ids":["deepseek:free"]},
            "limits":"50 requests/day"}"#);
        assert_eq!(Category::from_primary(&e), Category::FreeTier);
    }

    #[test]
    fn api_free_tier_without_any_free_marker_stays_apikey() {
        let e = entry(r#"{"id":"o","name":"O","category":"api-free-tier",
            "api":{"auth":"api-key","openai_compatible":true,"model_ids":["gpt-5"]},
            "limits":"see your account for values"}"#);
        assert_eq!(Category::from_primary(&e), Category::Apikey);
    }

    #[test]
    fn quota_parses_requests_and_tokens_out_of_prose() {
        let q = parse_quota("50 requests/day; 20 requests/minute per account");
        assert_eq!(q.rpd, Some(50));
        assert_eq!(q.rpm, Some(20));

        let q = parse_quota("Coding models: 30 requests/minute; 1,000 requests/day; 8,000 tokens/minute; 200,000 tokens/day");
        assert_eq!(q.rpm, Some(30));
        assert_eq!(q.rpd, Some(1_000));
        assert_eq!(q.tpm, Some(8_000));
        assert_eq!(q.tpd, Some(200_000));

        let q = parse_quota("15 RPM, 20K TPD");
        assert_eq!(q.rpm, Some(15));
        assert_eq!(q.tpd, Some(20_000));

        // unparseable prose stays None rather than being guessed
        let q = parse_quota("Usage allowance: see your account for values");
        assert!(q.is_empty(), "{q:?}");
    }

    #[test]
    fn monthly_token_budget_is_read_when_present() {
        let q = parse_quota("1,000,000 tokens/month on the free plan");
        assert_eq!(q.monthly_token_budget, Some(1_000_000));
    }

    #[test]
    fn probe_verdict_maps_statuses() {
        assert_eq!(ProbeVerdict::from_status(200), ProbeVerdict::Free);
        // 401 excludes: it is a definitive auth demand, not an unknown.
        assert_eq!(ProbeVerdict::from_status(401), ProbeVerdict::PaidOrInvalid);
        assert!(ProbeVerdict::from_status(401).is_excluding());
        assert!(!ProbeVerdict::from_status(401).is_unknown());
        assert_eq!(ProbeVerdict::from_status(402), ProbeVerdict::PaidOrInvalid);
        assert_eq!(ProbeVerdict::from_status(403), ProbeVerdict::PaidOrInvalid);
        assert_eq!(ProbeVerdict::from_status(429), ProbeVerdict::UnknownRetry);
        assert_eq!(ProbeVerdict::from_status(500), ProbeVerdict::UnknownError);
        assert_eq!(ProbeVerdict::from_status(503), ProbeVerdict::UnknownError);
    }

    #[test]
    fn auto_free_never_routes_unverified_or_apikey() {
        let base = Candidate {
            id: "x".into(),
            name: "X".into(),
            category: Category::FreeTier,
            url: None,
            api_base_url: None,
            key_url: None,
            card_required: false,
            offering: None,
            limits: None,
            quota: Quota::default(),
            trains_on_data: None,
            models: vec![],
            sources: vec![],
            source: Source::Primary,
            catalog_verified_at: None,
            catalog_probe: None,
            verified_at_ms: None,
            verified_by: VerifiedBy::Unverified,
            last_probe: None,
            guard: Guard::default(),
            enabled: false,
        };
        let now = now_ms();
        // Unverified → no
        assert!(!auto_free_eligible(&base, now));
        // Apikey → no, even when verified
        let mut apikey = base.clone();
        apikey.category = Category::Apikey;
        apikey.verified_by = VerifiedBy::Catalog;
        assert!(!auto_free_eligible(&apikey, now));
        // Guard blocks → no
        let mut blocked = base.clone();
        blocked.verified_by = VerifiedBy::Catalog;
        blocked.guard.unnamed_upstream = true;
        assert!(!auto_free_eligible(&blocked, now));
        // Free + catalog-verified + clean guard → yes
        let mut ok = base.clone();
        ok.category = Category::Free;
        ok.verified_by = VerifiedBy::Catalog;
        ok.verified_at_ms = Some(now);
        assert!(auto_free_eligible(&ok, now));
        // Catalog verification with no timestamp at all → no
        let mut timeless = ok.clone();
        timeless.verified_at_ms = None;
        assert!(!auto_free_eligible(&timeless, now));
        // Probe-verified within TTL → yes
        let mut probed = base.clone();
        probed.last_probe = Some(ProbeRecord {
            verdict: ProbeVerdict::Free,
            status: Some(200),
            at_ms: now,
            key_fingerprint: None,
            detail: None,
        });
        probed.verified_by = VerifiedBy::Probe;
        assert!(auto_free_eligible(&probed, now));
        // Expired probe → no
        probed.last_probe.as_mut().unwrap().at_ms = now - PROBE_TTL_MS - 1;
        assert!(!auto_free_eligible(&probed, now));
        // A paid/invalid probe → no
        probed.last_probe.as_mut().unwrap().verdict = ProbeVerdict::PaidOrInvalid;
        probed.last_probe.as_mut().unwrap().at_ms = now;
        assert!(!auto_free_eligible(&probed, now));
    }

    #[test]
    fn probe_cache_is_key_scoped_and_ttl_bounded() {
        let mut c = Candidate {
            id: "x".into(),
            name: "X".into(),
            category: Category::Free,
            url: None,
            api_base_url: None,
            key_url: None,
            card_required: false,
            offering: None,
            limits: None,
            quota: Quota::default(),
            trains_on_data: None,
            models: vec![],
            sources: vec![],
            source: Source::Primary,
            catalog_verified_at: None,
            catalog_probe: None,
            verified_at_ms: None,
            verified_by: VerifiedBy::Probe,
            last_probe: None,
            guard: Guard::default(),
            enabled: false,
        };
        let now = now_ms();
        c.last_probe = Some(ProbeRecord {
            verdict: ProbeVerdict::Free,
            status: Some(200),
            at_ms: now,
            key_fingerprint: Some(key_fingerprint("x", Some("sk-a"))),
            detail: None,
        });
        assert!(cached_verdict(&c, Some("sk-a"), now).is_some());
        // different key → miss
        assert!(cached_verdict(&c, Some("sk-b"), now).is_none());
        // expired → miss
        c.last_probe.as_mut().unwrap().at_ms = now - PROBE_TTL_MS - 1;
        assert!(cached_verdict(&c, Some("sk-a"), now).is_none());
        // fingerprint never contains the key material
        let fp = key_fingerprint("x", Some("sk-live-secret"));
        assert!(!fp.contains("sk-live-secret"));
    }

    #[test]
    fn chat_url_normalises_endpoints() {
        assert_eq!(
            chat_url("https://api.x.example/v1"),
            "https://api.x.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://api.x.example/v1/"),
            "https://api.x.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://api.x.example/v1/models"),
            "https://api.x.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://text.x.example/openai"),
            "https://text.x.example/openai/v1/chat/completions"
        );
    }

    #[test]
    fn merge_drops_watchlisted_and_archived_and_adds_unknown_secondary() {
        let primary: PrimaryIndex = serde_json::from_str(
            r#"{
              "entries": [
                {"id":"keep","name":"Keep","category":"api-free-tier","free_part":"models",
                 "api":{"auth":"api-key","openai_compatible":true,"model_ids":["m:free"]},
                 "url":"https://keep.example","archived":false},
                {"id":"arch","name":"Arch","archived":true,"url":"https://arch.example"},
                {"id":"ret","name":"Ret","retired_on":"2026-01-01","url":"https://ret.example"},
                {"id":"wl","name":"Watched","category":"api-free-tier","free_part":"models",
                 "api":{"auth":"api-key","openai_compatible":true,"model_ids":["m:free"]},
                 "url":"https://watched.example"}
              ],
              "watchlist": [{"domains":["watched.example"],"name":"Watched","reason":"checked"}]
            }"#,
        )
        .unwrap();
        let secondary: SecondaryIndex = serde_json::from_str(
            r#"{"lastUpdated":"2026-11-15","providers":[
              {"name":"Keep","category":"provider_api","url":"https://keep.example",
               "baseUrl":"https://api.keep.example/v1","description":"free tier","models":[]},
              {"name":"Only Secondary","category":"provider_api","url":"https://only.example",
               "baseUrl":"https://api.only.example/v1","description":"permanent free tier","models":[]}
            ]}"#,
        )
        .unwrap();
        let merged = merge(&primary, Some(&secondary));
        let ids: Vec<&str> = merged.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"keep"), "{ids:?}");
        assert!(!ids.contains(&"arch"));
        assert!(!ids.contains(&"ret"));
        assert!(!ids.contains(&"wl"), "watchlisted row must be dropped: {ids:?}");
        assert!(ids.contains(&"only-secondary"), "{ids:?}");
        // primary wins over the secondary's row for the same provider
        assert_eq!(
            merged.iter().filter(|c| c.id == "keep").count(),
            1
        );
        // the secondary-only row is unverified and stays a candidate
        let sec = merged.iter().find(|c| c.source == Source::Secondary).unwrap();
        assert_eq!(sec.verified_by, VerifiedBy::Unverified);
        assert!(!sec.enabled);
        assert_eq!(sec.category, Category::Apikey);
    }

    #[test]
    fn sibling_data_licensing_is_flagged_by_registrable_domain() {
        assert!(shares_registrable_suffix("api.x.example", "x.example"));
        assert!(!shares_registrable_suffix("100milionseek.top", "devseek.space"));
        // a sibling domain that is itself watchlisted flags the row
        let primary: PrimaryIndex = serde_json::from_str(
            r#"{
              "entries": [{"id":"seek","name":"Seek","category":"api-free-tier",
                 "free_part":"models","no_account":true,"card_required":false,
                 "api":{"auth":"none","openai_compatible":true,"model_ids":["m:free"]},
                 "url":"https://100milionseek.top","offering":"a free pool, upstream provider unnamed"}],
              "watchlist": [{"domains":["100milionseek.top","devseek.space"],"name":"100milionseek"}]
            }"#,
        )
        .unwrap();
        // the domain is watchlisted → dropped outright
        let merged = merge(&primary, None);
        assert!(merged.is_empty());
    }

    #[test]
    fn candidates_round_trip_through_json() {
        let c = Candidate {
            id: "r".into(),
            name: "R".into(),
            category: Category::FreeTier,
            url: Some("https://r.example".into()),
            api_base_url: Some("https://api.r.example/v1".into()),
            key_url: None,
            card_required: false,
            offering: None,
            limits: Some("30 requests/minute".into()),
            quota: parse_quota("30 requests/minute"),
            trains_on_data: Some(false),
            models: vec!["m:free".into()],
            sources: vec!["https://r.example/docs".into()],
            source: Source::Primary,
            catalog_verified_at: Some("2026-12-06".into()),
            catalog_probe: None,
            verified_at_ms: None,
            verified_by: VerifiedBy::Catalog,
            last_probe: None,
            guard: Guard::default(),
            enabled: false,
        };
        let text = serde_json::to_string(&c).unwrap();
        assert!(!text.contains("\"enabled\":true"));
        let back: Candidate = serde_json::from_str(&text).unwrap();
        assert_eq!(back.quota.rpm, Some(30));
        assert_eq!(back.category, Category::FreeTier);
    }

    #[test]
    fn secondary_schema_tolerates_nulls_and_placeholder_rows() {
        // The secondary ships `id: null` placeholder rows ("+ 55 more models")
        // and null country/flag fields; none may break the parse.
        let idx: SecondaryIndex = serde_json::from_str(
            r#"{
              "lastUpdated": "2026-11-15",
              "providers": [{
                "name": "Cohere", "category": "provider_api", "country": null, "flag": null,
                "url": "https://dashboard.cohere.com/api-keys",
                "baseUrl": "https://api.cohere.com/v2",
                "description": "Free trial keys.",
                "footnoteRef": null,
                "models": [
                  {"id": "command-a", "name": "command-a", "rateLimit": "10K neurons/day"},
                  {"id": null, "name": "+ 55 more models", "context": "Varies"}
                ]
              }]
            }"#,
        )
        .unwrap();
        assert_eq!(idx.providers.len(), 1);
        let p = &idx.providers[0];
        assert_eq!(p.name, "Cohere");
        // the null-id placeholder row is dropped, the real one kept
        assert_eq!(p.models.iter().filter_map(|m| m.id.clone()).collect::<Vec<_>>(), vec!["command-a".to_string()]);
    }

    fn catalog_candidate(now: u128) -> Candidate {
        Candidate {
            id: "x".into(),
            name: "X".into(),
            category: Category::FreeTier,
            url: Some("https://x.example".into()),
            api_base_url: Some("https://api.x.example/v1".into()),
            key_url: None,
            card_required: false,
            offering: None,
            limits: None,
            quota: Quota::default(),
            trains_on_data: None,
            models: vec!["m:free".into()],
            sources: vec![],
            source: Source::Primary,
            catalog_verified_at: None,
            catalog_probe: None,
            verified_at_ms: Some(now),
            verified_by: VerifiedBy::Catalog,
            last_probe: None,
            guard: Guard::default(),
            enabled: false,
        }
    }

    fn probe_record(status: u16, at_ms: u128) -> ProbeRecord {
        ProbeRecord {
            verdict: ProbeVerdict::from_status(status),
            status: Some(status),
            at_ms,
            key_fingerprint: None,
            detail: None,
        }
    }

    #[test]
    fn paid_verdict_is_sticky_against_catalog_until_a_fresh_probe_clears_it() {
        let now = catalog_verified_ms("2026-12-17").unwrap();
        for status in [401, 402, 403] {
            // Even a verdict older than the probe TTL excludes, and a fresh
            // catalog verification must not upgrade it back to eligible.
            let mut c = catalog_candidate(now);
            c.last_probe = Some(probe_record(status, now - PROBE_TTL_MS - 1));
            assert!(!auto_free_eligible(&c, now), "status {status}");

            // Re-applying the cached verdict across a catalog refresh keeps
            // the exclusion (and marks the row probe-verified).
            let mut refreshed = catalog_candidate(now);
            apply_cached_probe(
                &mut refreshed,
                probe_record(status, now - PROBE_TTL_MS - 1),
                now,
            );
            assert_eq!(refreshed.verified_by, VerifiedBy::Probe);
            assert!(!auto_free_eligible(&refreshed, now), "status {status}");

            // An unknown verdict proves nothing and must not erase it.
            apply_probe_record(&mut refreshed, probe_record(429, now), now);
            assert_eq!(
                refreshed.last_probe.as_ref().unwrap().verdict,
                ProbeVerdict::PaidOrInvalid
            );
            assert!(!auto_free_eligible(&refreshed, now), "status {status}");

            // Only a fresh definitive probe clears it.
            apply_probe_record(&mut refreshed, probe_record(200, now), now);
            assert!(auto_free_eligible(&refreshed, now), "status {status}");

            // And a fresh paid verdict replaces a free claim just as firmly.
            apply_probe_record(&mut refreshed, probe_record(status, now), now);
            assert!(!auto_free_eligible(&refreshed, now), "status {status}");
        }
    }

    #[test]
    fn catalog_verification_expires_after_the_ttl() {
        assert_eq!(catalog_verified_ms("1970-01-01"), Some(0));
        assert_eq!(catalog_verified_ms("1970-01-02"), Some(86_400_000));
        assert!(catalog_verified_ms("2024-02-29").is_some());
        assert_eq!(catalog_verified_ms("2023-02-29"), None);
        assert_eq!(catalog_verified_ms("not a date"), None);
        assert_eq!(catalog_verified_ms("2026-13-01"), None);

        let verified = catalog_verified_ms("2026-12-10").unwrap();
        let mut c = catalog_candidate(verified);
        c.verified_at_ms = None;
        c.catalog_verified_at = Some("2026-12-10".into());
        assert!(auto_free_eligible(&c, verified + VERIFICATION_TTL_MS));
        assert!(!auto_free_eligible(
            &c,
            verified + VERIFICATION_TTL_MS + 1
        ));

        // Re-fetching the catalog (fresh verified_at_ms) does not renew a
        // stale catalog verification date.
        let later = verified + VERIFICATION_TTL_MS + 1;
        c.verified_at_ms = Some(later);
        assert!(!auto_free_eligible(&c, later));

        // Nor does a fresh catalog date renew an expired fetch timestamp.
        let mut c = catalog_candidate(verified);
        c.catalog_verified_at = Some("2026-12-10".into());
        assert!(!auto_free_eligible(&c, later));

        // An unparseable or far-future catalog date is not a verification.
        let mut c = catalog_candidate(verified);
        c.catalog_verified_at = Some("sometime".into());
        assert!(!auto_free_eligible(&c, verified));
        c.catalog_verified_at = Some("2027-06-01".into());
        assert!(!auto_free_eligible(&c, verified));

        // At merge time a stale/unparseable last_verified is Unverified,
        // a fresh one is Catalog.
        let e = entry(
            r#"{"id":"o","name":"O","category":"api-free-tier","free_part":"models",
                "url":"https://o.example","last_verified":"2026-12-10",
                "api":{"auth":"api-key","model_ids":["m:free"]}}"#,
        );
        let fresh = primary_candidate(&e, &BTreeSet::new(), verified);
        assert_eq!(fresh.verified_by, VerifiedBy::Catalog);
        let stale = primary_candidate(&e, &BTreeSet::new(), later);
        assert_eq!(stale.verified_by, VerifiedBy::Unverified);
        assert!(!auto_free_eligible(&stale, later));
    }

    #[test]
    fn free_allowance_false_positives_do_not_count() {
        let tier = |json: &str| Category::from_primary(&entry(json));
        let base = |extra: &str| {
            format!(
                r#"{{"id":"o","name":"O","category":"api-free-tier",
                    "api":{{"auth":"api-key","model_ids":["gpt-5"]}}{extra}}}"#
            )
        };
        // Model ids merely containing "free" are not a free allowance.
        assert_eq!(
            tier(r#"{"id":"o","name":"O","category":"api-free-tier",
                "api":{"auth":"api-key","model_ids":["freedom-model","carefree","freeform"]}}"#),
            Category::Apikey
        );
        // Delimited free markers still count.
        for model in ["m:free", "m-free", "free-m", "free"] {
            assert_eq!(
                tier(&format!(
                    r#"{{"id":"o","name":"O","category":"api-free-tier",
                        "api":{{"auth":"api-key","model_ids":["{model}"]}}}}"#
                )),
                Category::FreeTier,
                "{model}"
            );
        }
        // remaining_free false/0 (in its shapes) is exhausted, not free.
        for value in ["false", "0", "\"0\"", "\"false\"", "{\"amount\":0,\"unit\":\"requests\"}"] {
            assert_eq!(
                tier(&base(&format!(r#","remaining_free":{value}"#))),
                Category::Apikey,
                "{value}"
            );
        }
        for value in ["true", "5", "\"50 requests/day\""] {
            assert_eq!(
                tier(&base(&format!(r#","remaining_free":{value}"#))),
                Category::FreeTier,
                "{value}"
            );
        }
        // A quota amount of 0, or an inactive/no-account quota state, is not
        // an allowance; a positive active quota is.
        assert_eq!(
            tier(&base(
                r#","quotas":[{"amount":0,"unit":"requests","period":"day"}]"#
            )),
            Category::Apikey
        );
        assert_eq!(
            tier(&base(
                r#","quotas":[{"amount":50,"unit":"requests","period":"day","state":"no_account"}]"#
            )),
            Category::Apikey
        );
        assert_eq!(
            tier(&base(
                r#","quotas":[{"amount":50,"unit":"requests","period":"day"}]"#
            )),
            Category::FreeTier
        );
    }

    #[test]
    fn no_account_alone_does_not_count_as_free() {
        // No API corroboration at all.
        let bare = entry(
            r#"{"id":"p","name":"P","no_account":true,"card_required":false,
                "category":"api-free-tier"}"#,
        );
        assert_eq!(Category::from_primary(&bare), Category::Apikey);
        // Contradicted by an auth mode: at best the published allowance.
        let keyed = entry(
            r#"{"id":"p","name":"P","no_account":true,"card_required":false,
                "free_part":"models","category":"api-free-tier",
                "api":{"auth":"api-key","model_ids":["m:free"]}}"#,
        );
        assert_eq!(Category::from_primary(&keyed), Category::FreeTier);
        let oauth = entry(
            r#"{"id":"p","name":"P","no_account":true,"card_required":false,
                "category":"api-free-tier",
                "api":{"auth":"oauth","model_ids":["m"]}}"#,
        );
        assert_eq!(Category::from_primary(&oauth), Category::Apikey);
        // Corroborated no-auth still maps to Free (case-insensitively).
        let corroborated = entry(
            r#"{"id":"p","name":"P","no_account":true,"card_required":false,
                "category":"api-free-tier",
                "api":{"auth":"NONE","model_ids":["m"]}}"#,
        );
        assert_eq!(Category::from_primary(&corroborated), Category::Free);
    }

    #[test]
    fn watchlist_matching_is_case_insensitive_and_covers_secondary() {
        assert_eq!(
            domain_of("https://user:pass@Watched.Example.:8443/path?q=1"),
            "watched.example"
        );
        assert_eq!(domain_of("https://user@api.example.com"), "api.example.com");
        assert_eq!(domain_of("Example.COM:443"), "example.com");
        assert_eq!(domain_of("https://[::1]:8080/v1"), "::1");
        assert_eq!(domain_of("*.watched.example."), "watched.example");

        let primary: PrimaryIndex = serde_json::from_str(
            r#"{
              "entries": [
                {"id":"by-name","name":"WATCHED","category":"api-free-tier",
                 "free_part":"models","url":"https://clean.example",
                 "api":{"auth":"api-key","model_ids":["m:free"]}},
                {"id":"by-domain","name":"Other","category":"api-free-tier",
                 "free_part":"models",
                 "url":"https://user:pass@api.Watched.Example.:8443",
                 "api":{"auth":"api-key","model_ids":["m:free"]}},
                {"id":"by-api","name":"Third","category":"api-free-tier",
                 "free_part":"models","url":"https://third.example",
                 "api":{"auth":"api-key","base_url":"https://watched.example/v1",
                        "model_ids":["m:free"]}},
                {"id":"keep","name":"Keep","category":"api-free-tier",
                 "free_part":"models","url":"https://notwatched.example",
                 "api":{"auth":"api-key","model_ids":["m:free"]}}
              ],
              "watchlist": [{"domains":["https://Watched.Example./"],"name":"watched"}]
            }"#,
        )
        .unwrap();
        let secondary: SecondaryIndex = serde_json::from_str(
            r#"{"providers":[
              {"name":"Watched","url":"https://elsewhere.example",
               "baseUrl":"https://api.elsewhere.example/v1","description":"free","models":[]},
              {"name":"Sneaky","url":"https://sneaky.example",
               "baseUrl":"https://user@api.watched.example.:443/v1",
               "description":"free","models":[]},
              {"name":"Only Secondary","url":"https://only.example",
               "baseUrl":"https://api.only.example/v1","description":"free","models":[]}
            ]}"#,
        )
        .unwrap();
        let merged = merge(&primary, Some(&secondary));
        let ids: Vec<&str> = merged.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["keep", "only-secondary"], "{ids:?}");
        // The secondary's camelCase baseUrl is actually read, not dropped.
        let sec = merged.iter().find(|c| c.id == "only-secondary").unwrap();
        assert_eq!(sec.api_base_url.as_deref(), Some("https://api.only.example/v1"));
    }

    #[test]
    fn registrable_handles_country_code_second_level() {
        assert_eq!(registrable("a.b.co.uk"), "b.co.uk");
        assert_eq!(registrable("api.groq.com"), "groq.com");
        assert_eq!(registrable("www.example.com"), "example.com");
    }
}
