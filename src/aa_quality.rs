//! Artificial Analysis quality data for the `decision` combo strategy.
//!
//! Opt-in: nothing here runs until the operator configures their own
//! Artificial Analysis API key (`OMNIROUTE_ARTIFICIAL_ANALYSIS_API_KEY`,
//! `ARTIFICIAL_ANALYSIS_API_KEY`, or `[artificial_analysis] api_key` in
//! `omniroute.toml`). The key is only ever sent to
//! `artificialanalysis.ai` in the `x-api-key` header; it is never logged,
//! persisted, or returned by any endpoint.
//!
//! Budget discipline: the free tier allows 100 requests per 24 hours, and
//! this gateway caps itself far below that — at most
//! [`DAILY_REQUEST_CAP`] requests per UTC day, enforced by a persisted
//! counter that is incremented *before* each request so restarts and
//! failures cannot spend past the cap. A full refresh is one request per
//! page (page size 200, five pages at last verification), the snapshot is
//! persisted in the data dir, and refresh is stale-while-revalidate: the
//! previous snapshot keeps scoring while a refresh runs, and a failed
//! refresh leaves it in place (fail-soft — routing never depends on this
//! feed being reachable).
//!
//! Matching is deliberately conservative and neutral on a miss: a gateway
//! model id is normalised (provider prefix, `-free`/`:free`, date and
//! quantisation suffixes, `.`/`_`/space separators) and looked up against
//! each Artificial Analysis model's slug and name. An unmatched model — or
//! a matched model whose relevant index is null — scores exactly neutral,
//! never a penalty: missing data must not punish a candidate. See
//! `docs/aa-quality.md` for the operator/dashboard contract, including the
//! attribution Artificial Analysis requires wherever its data is shown.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

/// Free-tier language-models endpoint (the plain sibling is Pro-only).
pub const API_URL: &str = "https://artificialanalysis.ai/api/v2/language/models/free";

/// Attribution Artificial Analysis requires wherever free-tier data is
/// displayed. The dashboard must render this text (linked to
/// [`ATTRIBUTION_URL`]) next to any index, score, or ranking derived from
/// this snapshot.
pub const ATTRIBUTION_TEXT: &str = "Benchmark data from Artificial Analysis";
pub const ATTRIBUTION_URL: &str = "https://artificialanalysis.ai";

/// Hard cap on Artificial Analysis requests per UTC day. One full refresh
/// at the verified catalog size (5 pages x 200) spends the whole cap, so a
/// refresh happens at most once a day and a failed refresh is not retried
/// until the next UTC day — the stale snapshot carries routing meanwhile.
pub const DAILY_REQUEST_CAP: u32 = 5;

/// Pages fetched per refresh; the same number as the daily cap, so one
/// refresh can never exceed the day's budget on its own. If the catalog
/// outgrows this, the snapshot is marked `truncated` in the status API
/// rather than silently spending more requests.
pub const MAX_PAGES: u32 = 5;

/// A snapshot older than this is stale and eligible for revalidation.
pub const REFRESH_INTERVAL_MS: u128 = 24 * 3_600_000;

/// The three headline indices the decision router scores on. Each is
/// independently nullable upstream; `None` means "not measured", which
/// scores neutral rather than zero-quality.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AaQuality {
    pub intelligence: Option<f64>,
    pub coding: Option<f64>,
    pub agentic: Option<f64>,
}

impl AaQuality {
    fn is_empty(&self) -> bool {
        self.intelligence.is_none() && self.coding.is_none() && self.agentic.is_none()
    }
}

/// One Artificial Analysis model row, retained as published (pricing and
/// performance kept verbatim for the status/dashboard surface; routing
/// only reads the indices).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AaModel {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub creator: Option<String>,
    #[serde(default)]
    pub release_date: Option<String>,
    #[serde(default)]
    pub intelligence: Option<f64>,
    #[serde(default)]
    pub coding: Option<f64>,
    #[serde(default)]
    pub agentic: Option<f64>,
    /// Remaining numeric `evaluations` entries (capability indices),
    /// retained under their upstream keys.
    #[serde(default)]
    pub capabilities: BTreeMap<String, f64>,
    #[serde(default)]
    pub pricing: Option<serde_json::Value>,
    #[serde(default)]
    pub performance_v3: Option<serde_json::Value>,
}

/// A matched gateway model: the (possibly averaged) quality plus which
/// Artificial Analysis rows produced it, for the status API.
#[derive(Debug, Clone, PartialEq)]
pub struct AaMatch {
    pub quality: AaQuality,
    pub names: Vec<String>,
    pub slugs: Vec<String>,
    pub matched_key: String,
}

/// One fetched catalog snapshot plus its match index. The index is rebuilt
/// on install and never serialised.
#[derive(Debug)]
pub struct Snapshot {
    pub fetched_at_ms: u128,
    pub intelligence_index_version: Option<String>,
    pub tier: Option<String>,
    pub total_pages: Option<u32>,
    pub truncated: bool,
    pub models: Vec<AaModel>,
    index: HashMap<String, Vec<usize>>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct CacheFile {
    #[serde(default = "default_schema_version")]
    schema_version: u32,
    fetched_at_ms: u128,
    #[serde(default)]
    intelligence_index_version: Option<String>,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    total_pages: Option<u32>,
    #[serde(default)]
    truncated: bool,
    models: Vec<AaModel>,
}

fn default_schema_version() -> u32 {
    1
}

impl Snapshot {
    pub fn new(
        fetched_at_ms: u128,
        intelligence_index_version: Option<String>,
        tier: Option<String>,
        total_pages: Option<u32>,
        truncated: bool,
        models: Vec<AaModel>,
    ) -> Self {
        let mut index: HashMap<String, Vec<usize>> = HashMap::new();
        for (position, model) in models.iter().enumerate() {
            for key in model_keys(model) {
                let rows = index.entry(key).or_default();
                if !rows.contains(&position) {
                    rows.push(position);
                }
            }
        }
        Self {
            fetched_at_ms,
            intelligence_index_version,
            tier,
            total_pages,
            truncated,
            models,
            index,
        }
    }

    pub fn is_stale(&self, now_ms: u128) -> bool {
        now_ms.saturating_sub(self.fetched_at_ms) > REFRESH_INTERVAL_MS
    }

    /// Match one gateway model id against the snapshot. `None` is a
    /// neutral miss, never an error.
    pub fn lookup(&self, model: &str) -> Option<AaMatch> {
        for key in lookup_keys(model) {
            let Some(rows) = self.index.get(&key) else {
                continue;
            };
            // Several rows under one key are effort/variant rows of the
            // same model (e.g. "GPT-5 (high)" / "GPT-5 (low)" both reduce
            // to `gpt-5`); the gateway cannot know which effort a relay
            // serves, so the family average is the honest figure rather
            // than the most flattering variant.
            let average = |pick: fn(&AaModel) -> Option<f64>| {
                let values: Vec<f64> = rows
                    .iter()
                    .filter_map(|&row| pick(&self.models[row]))
                    .filter(|value| value.is_finite())
                    .collect();
                (!values.is_empty())
                    .then(|| values.iter().sum::<f64>() / values.len() as f64)
            };
            let quality = AaQuality {
                intelligence: average(|model| model.intelligence),
                coding: average(|model| model.coding),
                agentic: average(|model| model.agentic),
            };
            if quality.is_empty() {
                // Matched by name but unmeasured: neutral, and do not fall
                // through to a looser key that might name a different model.
                return None;
            }
            return Some(AaMatch {
                quality,
                names: rows.iter().map(|&row| self.models[row].name.clone()).collect(),
                slugs: rows
                    .iter()
                    .filter_map(|&row| self.models[row].slug.clone())
                    .collect(),
                matched_key: key,
            });
        }
        None
    }
}

/// Normalise an id/name/slug into a match key: lowercase, every
/// non-alphanumeric run becomes one `-`. With `strip_suffixes`, routing
/// decorations that do not change the underlying weights are also removed
/// (`-free`, `-contributor`, `-latest`, quantisation tags, release-date
/// stamps) so `glm-4.7-free`, `z-ai/glm-4.7:free` and the Artificial
/// Analysis slug `glm-4-7` all land on one key. Exact (unstripped) keys
/// are always tried first, so a model literally named `x-free` still
/// matches its own row before the stripped family key.
pub fn normalize_key(raw: &str, strip_suffixes: bool) -> String {
    let mut key = String::with_capacity(raw.len());
    for ch in raw.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            key.push(ch);
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    while key.ends_with('-') {
        key.pop();
    }
    if strip_suffixes {
        loop {
            let before = key.clone();
            for suffix in [
                "-free",
                "-contributor",
                "-latest",
                "-awq",
                "-gptq",
                "-gguf",
                "-fp8",
                "-fp16",
                "-int4",
                "-int8",
                "-quantized",
            ] {
                if let Some(stripped) = key.strip_suffix(suffix) {
                    if !stripped.is_empty() {
                        key = stripped.to_string();
                    }
                }
            }
            // Release-date stamps: `-20250101` or `-2025-01-01`.
            let tokens: Vec<&str> = key.split('-').collect();
            if tokens.len() >= 2 {
                let last = tokens[tokens.len() - 1];
                if last.len() == 8
                    && last.bytes().all(|byte| byte.is_ascii_digit())
                    && last.starts_with("20")
                {
                    key = tokens[..tokens.len() - 1].join("-");
                } else if tokens.len() >= 4 {
                    let (year, month, day) = (
                        tokens[tokens.len() - 3],
                        tokens[tokens.len() - 2],
                        tokens[tokens.len() - 1],
                    );
                    if year.len() == 4
                        && year.starts_with("20")
                        && month.len() == 2
                        && day.len() == 2
                        && [year, month, day]
                            .iter()
                            .all(|token| token.bytes().all(|byte| byte.is_ascii_digit()))
                    {
                        key = tokens[..tokens.len() - 3].join("-");
                    }
                }
            }
            if key == before {
                break;
            }
        }
    }
    key
}

/// Keys one Artificial Analysis row answers to: slug and name, exact and
/// suffix-stripped, plus the name with any parenthetical effort/variant
/// qualifier removed (`GPT-5 (high)` also answers to `gpt-5`).
fn model_keys(model: &AaModel) -> Vec<String> {
    let mut keys = Vec::new();
    let mut push = |raw: &str| {
        for strip in [false, true] {
            let key = normalize_key(raw, strip);
            if !key.is_empty() && !keys.contains(&key) {
                keys.push(key);
            }
        }
    };
    if let Some(slug) = model.slug.as_deref() {
        push(slug);
    }
    push(&model.name);
    if let Some(open) = model.name.find('(') {
        push(model.name[..open].trim());
    }
    keys
}

/// Candidate keys for one gateway model id, most specific first: the bare
/// id (provider prefix dropped), the full prefixed id, `-instruct`/`-chat`
/// /`-thinking` trims, then leading-token drops for creator-prefixed ids
/// (`anthropic-claude-sonnet-4-5`, `meta-llama-3-3-70b`). Looser keys are
/// only reached when every tighter key missed.
fn lookup_keys(model: &str) -> Vec<String> {
    let bare = model.rsplit('/').next().unwrap_or(model);
    let mut keys = Vec::new();
    let mut push_key = |key: String| {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    };
    for raw in [bare, model] {
        push_key(normalize_key(raw, false));
        push_key(normalize_key(raw, true));
    }
    let stripped = normalize_key(bare, true);
    for suffix in ["-instruct", "-chat", "-thinking", "-it"] {
        if let Some(trimmed) = stripped.strip_suffix(suffix) {
            push_key(trimmed.to_string());
        }
    }
    let tokens: Vec<&str> = stripped.split('-').collect();
    for drop in 1..=2 {
        if tokens.len() > drop + 1 {
            push_key(tokens[drop..].join("-"));
        }
    }
    keys
}

/// The decision router's quality term for one candidate.
///
/// Index choice follows the request: coding index for code, agentic index
/// for tool use (the mean of both when a request is both, e.g. an agentic
/// coding client), intelligence index otherwise; each falls back to the
/// others when the preferred index is unmeasured. The score is anchored
/// at 30 = neutral with 0.8 points per index point, clamped to
/// [-20, +30]: strong enough to order free models against each other and
/// to break capability ties, never enough on its own to outrank the +50
/// free term or an eligibility gate. Unmatched/unmeasured is exactly
/// `(0, None)` — neutral, never penalised.
pub fn quality_score(
    code: bool,
    has_tools: bool,
    quality: Option<AaQuality>,
) -> (i64, Option<&'static str>) {
    let Some(quality) = quality else {
        return (0, None);
    };
    let value = if code && has_tools {
        let values: Vec<f64> = [quality.coding, quality.agentic]
            .into_iter()
            .flatten()
            .collect();
        if values.is_empty() {
            quality.intelligence
        } else {
            Some(values.iter().sum::<f64>() / values.len() as f64)
        }
    } else if code {
        quality.coding.or(quality.intelligence).or(quality.agentic)
    } else if has_tools {
        quality.agentic.or(quality.intelligence).or(quality.coding)
    } else {
        quality.intelligence.or(quality.coding).or(quality.agentic)
    };
    let Some(value) = value.filter(|value| value.is_finite()) else {
        return (0, None);
    };
    let score = (((value - 30.0) * 0.8).round() as i64).clamp(-20, 30);
    let reason = if score < 0 {
        Some("aa-quality-low")
    } else {
        Some("aa-quality")
    };
    (score, reason)
}

// ---------------------------------------------------------------------------
// Upstream payload parsing
// ---------------------------------------------------------------------------

/// One parsed page of the free-tier endpoint.
#[derive(Debug)]
pub struct AaPage {
    pub tier: Option<String>,
    pub intelligence_index_version: Option<String>,
    pub total_pages: Option<u32>,
    pub page_size: Option<u32>,
    pub models: Vec<AaModel>,
}

fn numeric(value: Option<&serde_json::Value>) -> Option<f64> {
    value.and_then(serde_json::Value::as_f64).filter(|value| value.is_finite())
}

fn parse_model(value: &serde_json::Value) -> Option<AaModel> {
    let name = value.get("name")?.as_str()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let mut intelligence = None;
    let mut coding = None;
    let mut agentic = None;
    let mut capabilities = BTreeMap::new();
    if let Some(evaluations) = value.get("evaluations").and_then(serde_json::Value::as_object) {
        for (key, raw) in evaluations {
            let Some(number) = numeric(Some(raw)) else {
                continue;
            };
            let lowered = key.to_ascii_lowercase();
            if lowered.contains("intelligence") && intelligence.is_none() {
                intelligence = Some(number);
            } else if lowered.contains("coding") && coding.is_none() {
                coding = Some(number);
            } else if lowered.contains("agentic") && agentic.is_none() {
                agentic = Some(number);
            } else {
                capabilities.insert(key.clone(), number);
            }
        }
    }
    let creator = match value.get("model_creator") {
        Some(serde_json::Value::Object(object)) => object
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        Some(serde_json::Value::String(text)) => Some(text.clone()),
        _ => None,
    };
    Some(AaModel {
        id: value.get("id").and_then(serde_json::Value::as_str).map(str::to_string),
        name,
        slug: value.get("slug").and_then(serde_json::Value::as_str).map(str::to_string),
        creator,
        release_date: value
            .get("release_date")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        intelligence,
        coding,
        agentic,
        capabilities,
        pricing: value.get("pricing").cloned().filter(|value| !value.is_null()),
        performance_v3: value
            .get("performance_v3")
            .cloned()
            .filter(|value| !value.is_null()),
    })
}

/// Parse one page envelope: `tier`, `intelligence_index_version`,
/// `pagination`, `data`. Field spellings are read tolerantly (snake/camel)
/// and every index may be null; a page without a `data` array is an error
/// so a shape change fails soft onto the previous snapshot instead of
/// installing an empty one.
pub fn parse_page(payload: &str) -> Result<AaPage, String> {
    let root: serde_json::Value =
        serde_json::from_str(payload).map_err(|error| format!("invalid JSON: {error}"))?;
    let data = root
        .get("data")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "response has no data array".to_string())?;
    let pagination = root.get("pagination");
    let page_field = |names: &[&str]| -> Option<u32> {
        names.iter().find_map(|name| {
            pagination
                .and_then(|pagination| pagination.get(name))
                .and_then(serde_json::Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
        })
    };
    Ok(AaPage {
        tier: root.get("tier").and_then(serde_json::Value::as_str).map(str::to_string),
        intelligence_index_version: match root.get("intelligence_index_version") {
            Some(serde_json::Value::String(text)) => Some(text.clone()),
            Some(serde_json::Value::Number(number)) => Some(number.to_string()),
            _ => None,
        },
        total_pages: page_field(&["total_pages", "totalPages", "total_page_count", "pages"]),
        page_size: page_field(&["page_size", "pageSize", "per_page"]),
        models: data.iter().filter_map(parse_model).collect(),
    })
}

// ---------------------------------------------------------------------------
// Persistence: snapshot + daily request budget
// ---------------------------------------------------------------------------

pub fn snapshot_path(data_dir: &Path) -> PathBuf {
    data_dir.join("aa-quality.json")
}

fn budget_path(data_dir: &Path) -> PathBuf {
    data_dir.join("aa-quality-budget.json")
}

fn now_ms() -> u128 {
    crate::time::now_ms_u128()
}

/// UTC day number (days since the epoch) for the daily budget window.
fn utc_day(now_ms: u128) -> i64 {
    (now_ms / 86_400_000) as i64
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::write_atomic_private(path, bytes)
}

pub fn save_snapshot(data_dir: &Path, snapshot: &Snapshot) -> std::io::Result<()> {
    let cache = CacheFile {
        schema_version: default_schema_version(),
        fetched_at_ms: snapshot.fetched_at_ms,
        intelligence_index_version: snapshot.intelligence_index_version.clone(),
        tier: snapshot.tier.clone(),
        total_pages: snapshot.total_pages,
        truncated: snapshot.truncated,
        models: snapshot.models.clone(),
    };
    write_atomic(&snapshot_path(data_dir), &serde_json::to_vec(&cache)?)
}

pub fn load_snapshot(data_dir: &Path) -> Option<Snapshot> {
    let path = snapshot_path(data_dir);
    let text = match crate::read_regular_file_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "aa quality snapshot unreadable");
            return None;
        }
    };
    let cache: CacheFile = match serde_json::from_str(&text) {
        Ok(cache) => cache,
        Err(e) => {
            crate::quarantine_corrupt_state(&path, &e.to_string());
            return None;
        }
    };
    if cache.models.is_empty() {
        return None;
    }
    Some(Snapshot::new(
        cache.fetched_at_ms,
        cache.intelligence_index_version,
        cache.tier,
        cache.total_pages,
        cache.truncated,
        cache.models,
    ))
}

/// Persisted daily request counter. Incremented before each upstream
/// request so a crash mid-refresh still accounts for the spend.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Budget {
    pub utc_day: i64,
    pub requests: u32,
    #[serde(default)]
    pub last_attempt_ms: u128,
    #[serde(default)]
    pub last_error: Option<String>,
}

pub fn load_budget(data_dir: &Path) -> Budget {
    let path = budget_path(data_dir);
    match crate::read_regular_file_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(budget) => budget,
            Err(e) => {
                crate::quarantine_corrupt_state(&path, &e.to_string());
                Budget::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Budget::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "aa quality budget unreadable; starting fresh");
            Budget::default()
        }
    }
}

fn save_budget(data_dir: &Path, budget: &Budget) -> std::io::Result<()> {
    write_atomic(&budget_path(data_dir), &serde_json::to_vec(budget)?)
}

/// Reserve one upstream request against today's cap. Errors when the cap
/// is spent; the caller must not issue the request then.
fn reserve_request(data_dir: &Path) -> Result<(), String> {
    // Gate across the load-modify-save: a budget loaded before a
    // restore must not be written back over the restored file.
    let Some(_writer_gate) = crate::server::backup::try_restore_writer_gate() else {
        return Err("backup restore in progress; keeping the cached snapshot".to_string());
    };
    let now = now_ms();
    let today = utc_day(now);
    let mut budget = load_budget(data_dir);
    if budget.utc_day != today {
        budget.utc_day = today;
        budget.requests = 0;
    }
    if budget.requests >= DAILY_REQUEST_CAP {
        return Err(format!(
            "daily Artificial Analysis request cap reached ({DAILY_REQUEST_CAP}/day); keeping the cached snapshot"
        ));
    }
    budget.requests += 1;
    budget.last_attempt_ms = now;
    save_budget(data_dir, &budget).map_err(|error| format!("persist request budget: {error}"))?;
    Ok(())
}

fn record_outcome(data_dir: &Path, error: Option<String>) {
    let Some(_writer_gate) = crate::server::backup::try_restore_writer_gate() else {
        return;
    };
    let mut budget = load_budget(data_dir);
    budget.last_error = error;
    if let Err(error) = save_budget(data_dir, &budget) {
        tracing::warn!(%error, "failed to persist Artificial Analysis budget outcome");
    }
}

/// Requests already spent in the current UTC day.
pub fn requests_today(data_dir: &Path) -> u32 {
    let budget = load_budget(data_dir);
    if budget.utc_day == utc_day(now_ms()) {
        budget.requests
    } else {
        0
    }
}

// ---------------------------------------------------------------------------
// Process-wide snapshot
// ---------------------------------------------------------------------------

static CURRENT: OnceLock<RwLock<Option<Arc<Snapshot>>>> = OnceLock::new();

fn shared() -> &'static RwLock<Option<Arc<Snapshot>>> {
    CURRENT.get_or_init(|| RwLock::new(None))
}

pub fn install(snapshot: Snapshot) {
    *shared().write().unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(snapshot));
}

pub fn current() -> Option<Arc<Snapshot>> {
    shared()
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// Is a usable snapshot installed? Lets the decision strategy engage on
/// quality alone (a plain request with no content signal) only when the
/// operator opted in and data actually landed.
pub fn is_active() -> bool {
    current().is_some_and(|snapshot| !snapshot.models.is_empty())
}

/// Quality for one gateway model id from the installed snapshot.
pub fn lookup(model: &str) -> Option<AaQuality> {
    current()?.lookup(model).map(|matched| matched.quality)
}

/// Load the persisted snapshot (if any) so a restart scores immediately,
/// before any revalidation. Returns the model count.
pub fn bootstrap(data_dir: &Path) -> usize {
    match load_snapshot(data_dir) {
        Some(snapshot) => {
            let count = snapshot.models.len();
            install(snapshot);
            count
        }
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// Refresh
// ---------------------------------------------------------------------------

/// Fetch every page (bounded by [`MAX_PAGES`] and the daily cap), persist,
/// and install. Any failure leaves the previous snapshot untouched and
/// returns the reason; the API key never appears in errors or logs.
pub async fn refresh(api_key: &str, data_dir: &Path) -> Result<usize, String> {
    let client = reqwest::Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
        // The key must only ever reach artificialanalysis.ai: refuse
        // redirects rather than following one with the header attached.
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|error| format!("build client: {error}"))?;

    let result = fetch_all_pages(&client, api_key, data_dir).await;
    match &result {
        Ok(snapshot) => {
            if let Err(error) = save_snapshot(data_dir, snapshot) {
                let message = format!("persist snapshot: {error}");
                record_outcome(data_dir, Some(message.clone()));
                return Err(message);
            }
            let count = snapshot.models.len();
            install(Snapshot::new(
                snapshot.fetched_at_ms,
                snapshot.intelligence_index_version.clone(),
                snapshot.tier.clone(),
                snapshot.total_pages,
                snapshot.truncated,
                snapshot.models.clone(),
            ));
            record_outcome(data_dir, None);
            Ok(count)
        }
        Err(message) => {
            record_outcome(data_dir, Some(message.clone()));
            Err(message.clone())
        }
    }
}

async fn fetch_all_pages(
    client: &reqwest::Client,
    api_key: &str,
    data_dir: &Path,
) -> Result<Snapshot, String> {
    let mut models: Vec<AaModel> = Vec::new();
    let mut tier = None;
    let mut index_version = None;
    let mut total_pages = None;
    let mut page = 1u32;
    loop {
        reserve_request(data_dir)?;
        let response = client
            .get(format!("{API_URL}?page={page}"))
            .header("x-api-key", api_key)
            .send()
            .await
            .map_err(|error| format!("request page {page} failed: {}", error.without_url()))?;
        if !response.status().is_success() {
            return Err(format!(
                "Artificial Analysis answered HTTP {} on page {page}",
                response.status().as_u16()
            ));
        }
        let payload = crate::upstream::executor::read_response_text_capped(
            response,
            crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
        )
        .await
        .map_err(|error| format!("read page {page}: {error}"))?;
        let parsed = parse_page(&payload).map_err(|error| format!("page {page}: {error}"))?;
        if page == 1 {
            tier = parsed.tier.clone();
            index_version = parsed.intelligence_index_version.clone();
            total_pages = parsed.total_pages;
        }
        let received = parsed.models.len();
        models.extend(parsed.models);

        let last_page = match total_pages {
            Some(total) => page >= total.min(MAX_PAGES),
            // No pagination metadata: a short page is the last one.
            None => received < parsed.page_size.unwrap_or(200) as usize,
        };
        if last_page || page >= MAX_PAGES {
            break;
        }
        page += 1;
    }
    if models.is_empty() {
        return Err("Artificial Analysis returned no models; keeping the cached snapshot".into());
    }
    Ok(Snapshot::new(
        now_ms(),
        index_version,
        tier,
        total_pages,
        total_pages.is_some_and(|total| total > MAX_PAGES),
        models,
    ))
}

/// Background revalidation: check hourly, fetch only when the snapshot is
/// missing or older than [`REFRESH_INTERVAL_MS`], and let the persisted
/// daily cap refuse anything beyond [`DAILY_REQUEST_CAP`] requests. The
/// installed snapshot keeps scoring throughout (stale-while-revalidate).
pub fn spawn_background(data_dir: PathBuf, api_key: String) {
    tokio::spawn(async move {
        loop {
            let stale = current().is_none_or(|snapshot| snapshot.is_stale(now_ms()));
            if stale {
                match refresh(&api_key, &data_dir).await {
                    Ok(count) => {
                        tracing::info!(
                            "artificial analysis quality snapshot refreshed: {count} models ({ATTRIBUTION_TEXT})"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(
                            "artificial analysis quality refresh failed; keeping cached snapshot: {error}"
                        );
                    }
                }
            }
            crate::sleep_wall(std::time::Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_snapshot() -> Snapshot {
        // Shape mirrors the verified free-tier envelope: tier,
        // intelligence_index_version, pagination, data[] with nullable
        // evaluations, pricing, performance_v3.
        let page = parse_page(
            r#"{
              "tier": "free",
              "intelligence_index_version": 5.1,
              "pagination": {"page": 1, "page_size": 200, "total_pages": 5, "total": 941},
              "data": [
                {"id": "aa-1", "name": "GLM-4.7", "slug": "glm-4-7",
                 "release_date": "2025-12-01",
                 "model_creator": {"name": "Z AI"},
                 "evaluations": {"artificial_analysis_intelligence_index": 42.5,
                                 "artificial_analysis_coding_index": 55.0,
                                 "artificial_analysis_agentic_index": null,
                                 "math_index": 61.0},
                 "pricing": {"price_1m_input_tokens": 0.6, "price_1m_output_tokens": 2.2},
                 "performance_v3": {"median_output_tokens_per_second": 80.0}},
                {"id": "aa-2", "name": "GPT-5 (high)", "slug": "gpt-5-high",
                 "model_creator": {"name": "OpenAI"},
                 "evaluations": {"intelligence_index": 60.0, "coding_index": 70.0,
                                 "agentic_index": 50.0}},
                {"id": "aa-3", "name": "GPT-5 (low)", "slug": "gpt-5-low",
                 "model_creator": {"name": "OpenAI"},
                 "evaluations": {"intelligence_index": 40.0, "coding_index": 50.0,
                                 "agentic_index": 30.0}},
                {"id": "aa-4", "name": "Llama 3.3 70B", "slug": "llama-3-3-70b",
                 "model_creator": {"name": "Meta"},
                 "evaluations": {"intelligence_index": 25.0, "coding_index": null,
                                 "agentic_index": null}},
                {"id": "aa-5", "name": "Unmeasured Model", "slug": "unmeasured-model",
                 "evaluations": {"intelligence_index": null, "coding_index": null,
                                 "agentic_index": null}}
              ]
            }"#,
        )
        .expect("fixture parses");
        assert_eq!(page.tier.as_deref(), Some("free"));
        assert_eq!(page.intelligence_index_version.as_deref(), Some("5.1"));
        assert_eq!(page.total_pages, Some(5));
        assert_eq!(page.page_size, Some(200));
        Snapshot::new(1_000, page.intelligence_index_version, page.tier, page.total_pages, false, page.models)
    }

    #[test]
    fn parse_page_retains_indices_capabilities_pricing_and_performance() {
        let snapshot = fixture_snapshot();
        let glm = &snapshot.models[0];
        assert_eq!(glm.intelligence, Some(42.5));
        assert_eq!(glm.coding, Some(55.0));
        assert_eq!(glm.agentic, None, "null index stays unmeasured, not zero");
        assert_eq!(glm.capabilities.get("math_index"), Some(&61.0));
        assert_eq!(glm.creator.as_deref(), Some("Z AI"));
        assert!(glm.pricing.is_some() && glm.performance_v3.is_some());
        assert!(parse_page(r#"{"tier":"free"}"#).is_err(), "no data array is an error");
    }

    #[test]
    fn matching_normalises_provider_free_date_and_creator_prefixes() {
        let snapshot = fixture_snapshot();
        // Relay/free spellings of the same weights land on the AA row.
        for id in ["glm-4.7-free", "z-ai/glm-4.7:free", "glm-4-7", "GLM_4.7"] {
            let matched = snapshot.lookup(id).unwrap_or_else(|| panic!("{id} should match"));
            assert_eq!(matched.quality.coding, Some(55.0), "{id}");
        }
        // Effort variants average under the family key; the exact variant
        // slug still resolves to its own row.
        let family = snapshot.lookup("openai/gpt-5").expect("family match");
        assert_eq!(family.quality.intelligence, Some(50.0));
        assert_eq!(family.names.len(), 2);
        let high = snapshot.lookup("gpt-5-high").expect("exact variant");
        assert_eq!(high.quality.intelligence, Some(60.0));
        // Creator-prefixed and -instruct ids reach the bare name.
        assert!(snapshot.lookup("meta-llama/llama-3.3-70b-instruct:free").is_some());
        assert!(snapshot.lookup("llama-3.3-70b-20241201").is_some());
        // Unmatched and matched-but-unmeasured are both neutral misses.
        assert!(snapshot.lookup("some-local-model").is_none());
        assert!(snapshot.lookup("unmeasured-model").is_none());
    }

    #[test]
    fn quality_score_picks_index_by_request_and_unmatched_is_neutral() {
        let quality = AaQuality {
            intelligence: Some(40.0),
            coding: Some(60.0),
            agentic: Some(20.0),
        };
        // Code reads coding, tools read agentic, general reads intelligence.
        assert!(quality_score(true, false, Some(quality)).0 > quality_score(false, false, Some(quality)).0);
        assert!(quality_score(false, true, Some(quality)).0 < 0);
        assert_eq!(
            quality_score(false, true, Some(quality)).1,
            Some("aa-quality-low")
        );
        // Code+tools averages coding and agentic (= 40 here, same as general).
        assert_eq!(
            quality_score(true, true, Some(quality)).0,
            quality_score(false, false, Some(quality)).0
        );
        // Neutral anchor and clamps.
        let at_anchor = AaQuality { intelligence: Some(30.0), ..Default::default() };
        assert_eq!(quality_score(false, false, Some(at_anchor)).0, 0);
        let frontier = AaQuality { intelligence: Some(95.0), ..Default::default() };
        assert_eq!(quality_score(false, false, Some(frontier)).0, 30);
        let weak = AaQuality { intelligence: Some(0.0), ..Default::default() };
        assert_eq!(quality_score(false, false, Some(weak)).0, -20);
        // Unmatched / unmeasured: exactly neutral, no reason token.
        assert_eq!(quality_score(true, true, None), (0, None));
        assert_eq!(quality_score(false, false, Some(AaQuality::default())), (0, None));
        // A null preferred index falls back instead of scoring neutral
        // when another index was measured.
        let coding_only = AaQuality { coding: Some(60.0), ..Default::default() };
        assert!(quality_score(false, false, Some(coding_only)).0 > 0);
    }

    #[test]
    fn snapshot_and_budget_persist_and_cap_the_day() {
        let dir = tempfile::tempdir().expect("tempdir");
        let snapshot = fixture_snapshot();
        save_snapshot(dir.path(), &snapshot).expect("save snapshot");
        let loaded = load_snapshot(dir.path()).expect("load snapshot");
        assert_eq!(loaded.models.len(), snapshot.models.len());
        assert_eq!(loaded.intelligence_index_version.as_deref(), Some("5.1"));
        assert_eq!(loaded.fetched_at_ms, 1_000);
        assert!(loaded.is_stale(1_000 + REFRESH_INTERVAL_MS + 1));
        assert!(!loaded.is_stale(1_000 + REFRESH_INTERVAL_MS - 1));
        assert!(loaded.lookup("glm-4.7-free").is_some(), "index rebuilt on load");

        // The persisted counter caps the UTC day even across "restarts"
        // (each reserve re-reads the file).
        for _ in 0..DAILY_REQUEST_CAP {
            reserve_request(dir.path()).expect("within cap");
        }
        assert!(reserve_request(dir.path()).is_err(), "cap refuses the next request");
        assert_eq!(requests_today(dir.path()), DAILY_REQUEST_CAP);
        record_outcome(dir.path(), Some("HTTP 500 on page 1".into()));
        assert_eq!(
            load_budget(dir.path()).last_error.as_deref(),
            Some("HTTP 500 on page 1")
        );
    }
}
