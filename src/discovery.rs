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
//!    [`Candidate::auto_free_eligible`] also requires a catalog `free_part` /
//!    a `:free` model id or an explicit no-account offering.
//!  * the upstream provider's identity. Where the catalog cannot name the
//!    operator, or a sibling domain licenses prompt/response data, the row is
//!    flagged [`Guard::unnamed_upstream`] and excluded from automatic routing
//!    (`100milionseek.top`, whose sibling `devseek.space` licenses data, is the
//!    catalog's own example).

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
        // An explicit no-account offering is the only unambiguous `Free`.
        if e.no_account
            && e.card_required != Some(true)
            && !matches!(e.api.as_ref().and_then(|a| a.auth.as_deref()), Some("api-key"))
        {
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
/// `"models"`) or an entry-level `remaining_free` both count; a quota row whose
/// `unit` is literally `usage` with no amount does not.
fn primary_publishes_free_allowance(e: &PrimaryEntry) -> bool {
    if e.free_part.as_deref() == Some("models") {
        return true;
    }
    if e.remaining_free.is_some() {
        return true;
    }
    if let Some(api) = &e.api {
        if api
            .model_ids
            .iter()
            .any(|id| id.ends_with(":free") || id.contains("free"))
        {
            return true;
        }
    }
    e.quotas
        .iter()
        .flatten()
        .any(|q| q.amount.is_some() && matches!(q.unit.as_deref(), Some("requests") | Some("tokens") | Some("neurons")))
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
    /// 402/403 — paywalled or the credential is invalid; excluded from
    /// auto/free routing.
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
            402 | 403 => ProbeVerdict::PaidOrInvalid,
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
        now_ms.saturating_sub(self.at_ms) <= PROBE_TTL_MS
    }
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
///    its entries). [`VerifiedBy::Unverified`] is never routable.
pub fn auto_free_eligible(c: &Candidate, now_ms: u128) -> bool {
    if !c.category.auto_free_capable() {
        return false;
    }
    if c.guard.blocked() {
        return false;
    }
    match c.verified_by {
        VerifiedBy::Probe => c
            .last_probe
            .as_ref()
            .is_some_and(|p| p.verdict.is_free() && p.fresh(now_ms)),
        VerifiedBy::Catalog => true,
        VerifiedBy::Unverified => false,
    }
}

/// Candidates that may be shown to the operator as auto/free capable.
pub fn auto_free_candidates<'a>(candidates: &'a [Candidate], now_ms: u128) -> Vec<&'a Candidate> {
    candidates
        .iter()
        .filter(|c| auto_free_eligible(c, now_ms))
        .collect()
}

// ── merge + persist ──────────────────────────────────────────────────────────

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
        let domain = domain_of(entry.url.as_deref().unwrap_or(""));
        if watch_domains.contains(&domain) || watch_names.contains(&entry.name) {
            continue;
        }
        seen_ids.insert(entry.id.clone());
        seen_domains.insert(domain);
        seen_names.insert(entry.name.to_ascii_lowercase());

        out.push(primary_candidate(entry, &watch_domains, now));
    }

    if let Some(sec) = secondary {
        for p in &sec.providers {
            let name_key = p.name.to_ascii_lowercase();
            let domain = domain_of(&p.url);
            let api_domain = domain_of(&p.base_url);
            let known = seen_names.contains(&name_key)
                || seen_domains.contains(&domain)
                || seen_domains.contains(&api_domain);
            if known {
                continue;
            }
            seen_names.insert(name_key);
            seen_domains.insert(domain);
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
    ) || e.remaining_free.is_some();
    let marketing_only = advertises_free && category == Category::Apikey;

    let guard = Guard {
        unnamed_upstream: unnamed,
        sibling_data_licensing: sibling_flagged,
        watchlisted: false, // watchlisted rows never reach here
        free_tier_marketing_only: marketing_only,
    };

    let verified_by = if e.last_verified.is_some() {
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
        url: Some(p.url.clone()),
        api_base_url: Some(p.base_url.clone()),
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
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let primary: PrimaryIndex = client
        .get(PRIMARY_URL)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("primary catalog: {e}"))?
        .json()
        .await
        .map_err(|e| format!("primary catalog parse: {e}"))?;

    let secondary: Option<SecondaryIndex> = match client.get(SECONDARY_URL).send().await {
        Ok(r) => match r.error_for_status() {
            Ok(resp) => resp.json().await.ok(),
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
        for c in &mut candidates {
            if let Some(record) = prior.get(&c.id) {
                c.last_probe = Some(record.clone());
                if record.verdict.is_free() {
                    c.verified_by = VerifiedBy::Probe;
                    c.verified_at_ms = Some(record.at_ms);
                }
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
        self.watchlist
            .iter()
            .flat_map(|w| w.domains.iter().map(|d| d.trim().to_ascii_lowercase()))
            .collect()
    }

    pub fn watchlist_names(&self) -> BTreeSet<String> {
        self.watchlist
            .iter()
            .flat_map(|w| w.name.iter().map(|n| n.to_ascii_lowercase()))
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
    #[serde(default)]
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
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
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
    #[serde(default)]
    pub max_output: Option<String>,
    #[serde(default)]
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
///  * `402`/`403` → [`ProbeVerdict::PaidOrInvalid`] (excluded from auto/free)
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
    if let Some(k) = key {
        req = req.bearer_auth(k);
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

fn domain_of(url: &str) -> String {
    let rest = url
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url);
    let host = rest
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or("");
    host.trim().to_ascii_lowercase()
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
        assert!(auto_free_eligible(&ok, now));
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

    #[test]
    fn registrable_handles_country_code_second_level() {
        assert_eq!(registrable("a.b.co.uk"), "b.co.uk");
        assert_eq!(registrable("api.groq.com"), "groq.com");
        assert_eq!(registrable("www.example.com"), "example.com");
    }
}
