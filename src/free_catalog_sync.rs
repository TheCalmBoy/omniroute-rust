//! Free-provider catalog sync (phase 3): opt-in overlay refresh from
//! mnfst/awesome-free-llm-apis (CC0-1.0), the sync source the operator
//! picked. See `docs/free-provider-catalog.md` ("Sync API") for the
//! contract the dashboard diff view builds against.
//!
//! Rules that define this module:
//!
//! * **Opt-in, persisted.** Nothing is fetched until the operator turns
//!   sync on (`$DATA_DIR/free-catalog-sync.json`, via the settings
//!   endpoint). The background job checks the same flag, so toggling
//!   needs no restart, and turning it off stops all fetching.
//! * **Diff preview before apply.** A fetch only ever writes a *pending*
//!   candidate plus its diff against the currently merged catalog.
//!   Applying requires the preview's id, so what lands is exactly what
//!   was previewed — never a silent background overwrite. The
//!   background job creates previews; it never applies them.
//! * **Local always wins.** Sync writes only the overlay file
//!   ([`crate::free_catalog::OVERLAY_FILE`]); the local overrides file
//!   is never read for writing, and the read-time merge already puts
//!   local last with tombstones an overlay cannot resurrect. Diff
//!   entries a local tombstone will mask are flagged as such.
//! * **Offline-safe.** A failed, malformed, or implausible fetch changes
//!   nothing: the last good overlay (and baseline) keep serving, the
//!   error is recorded in the sync state for the dashboard, and the
//!   next preview retries. Writes are tmp-file + rename, so a crash
//!   mid-apply cannot leave a half overlay.
//! * **Privacy boundary (Radar's, verbatim).** GET-only, no prompts,
//!   credentials, config, or telemetry leave the gateway — the source
//!   sees a source IP and a user-agent, nothing else.
//! * **Older data never resurrects.** mnfst is one source among several
//!   in the baseline. Where mnfst's `lastUpdated` is not newer than a
//!   baseline entry's `lastSeen`, the overlay entry only *enriches*
//!   (context, modalities, quota strings, evidence) and does not restate
//!   status/category/URLs — mirroring the generation-time rule in
//!   `tools/free-catalog/generate.py`, whose id/keyless/gate tables and
//!   rate-limit parsing this module ports. Trial/credit badging from a
//!   newer-or-equal baseline entry therefore survives a sync.
//! * **Base-URL discovery rides the same preview.** A real fetch also
//!   runs `free_catalog_discovery` (own registry, TS registry, mnfst,
//!   evidence mining, models.dev; unauthenticated probe) and folds the
//!   verdicts into the candidate overlay, so endpoint fills/changes
//!   appear in the diff as `baseUrl`/`baseUrlProvenance` changes and
//!   only land on apply. Discovery failures warn and degrade to the
//!   remaining sources; they never block the mnfst update. Local
//!   base-URL overrides and tombstones are left alone.
//! * **Removals retire with provenance, never vanish.** A model that
//!   existed only via the previous overlay and is no longer listed is
//!   kept in the new overlay as `discontinued` with `disabledBy`
//!   (source `mnfst`). A model the baseline also claims is *not*
//!   retired by mnfst dropping it — another source may still vouch for
//!   it — but the diff reports it under `removedFromSource`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Mutex;

use crate::free_catalog::{
    baseline, iso_date_to_days, load_layer, merge, today_iso, BaseUrlProvenance, CatalogFile,
    CatalogModel, CatalogProvider, CatalogSource, DisabledBy, QuotaHint, LOCAL_FILE,
    OVERLAY_FILE,
};
use crate::free_catalog_discovery::{self, Discovery};

/// Default sync source: mnfst `data.json` on GitHub raw (CC0-1.0).
/// `OMNIROUTE_FREE_CATALOG_SYNC_URL` overrides it (self-hosted mirror);
/// the override alone never enables sync — the persisted opt-in does.
pub const MNFST_DATA_URL: &str =
    "https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/data.json";
pub const SOURCE_ID: &str = "mnfst";
pub const SOURCE_NAME: &str = "mnfst/awesome-free-llm-apis";
pub const SOURCE_URL: &str = "https://github.com/mnfst/awesome-free-llm-apis";
pub const SOURCE_LICENSE: &str = "CC0-1.0";

/// Persisted opt-in + last-sync bookkeeping (not catalog data).
pub const STATE_FILE: &str = "free-catalog-sync.json";
/// Fetched-but-not-applied candidate + diff, awaiting operator review.
pub const PENDING_FILE: &str = "free-catalog-sync-pending.json";

/// Sanity caps: a fetch outside these is treated as malformed and
/// rejected whole, keeping the last good overlay.
const MAX_PROVIDERS: usize = 500;
const MAX_MODELS: usize = 5_000;
/// mnfst data.json + sources.json. Raised from 4 MiB: catalog
/// documents outgrow small caps (models.dev api.json already did),
/// and the read is streamed with this hard cap plus provider/model
/// sanity caps after parse, so a hostile body cannot OOM the gateway.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Diff lists are capped for payload size; counts stay exact.
const MAX_DIFF_ENTRIES: usize = 500;

/// Serializes preview/apply/settings so two dashboard tabs (or the
/// background job racing a manual preview) cannot interleave writes.
static SYNC_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    SYNC_LOCK.lock().unwrap_or_else(|poison| poison.into_inner())
}

/// Persisted sync state. `enabled` is the opt-in; the rest is
/// bookkeeping the dashboard renders (never catalog data itself).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncState {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub last_preview_at: Option<String>,
    #[serde(default)]
    pub last_applied_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_error_at: Option<String>,
}

pub fn load_state(data_dir: &Path) -> SyncState {
    let path = data_dir.join(STATE_FILE);
    match crate::read_regular_file_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(state) => state,
            Err(e) => {
                crate::quarantine_corrupt_state(&path, &e.to_string());
                SyncState::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SyncState::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "free catalog sync state unreadable; starting fresh");
            SyncState::default()
        }
    }
}

fn save_state(data_dir: &Path, state: &SyncState) -> Result<(), String> {
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    write_atomic(&data_dir.join(STATE_FILE), &text)
}

/// Write via a sibling tmp file + rename: readers see the old file or
/// the new one, never a torn write.
fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    crate::write_secret_file(path, text)
        .map_err(|e| format!("write {}: {e}", path.display()))
}

/// Turn the opt-in on/off. Turning it off also drops any pending
/// preview: a candidate fetched under the old consent should not be
/// applyable after the operator said stop.
pub fn set_enabled(data_dir: &Path, enabled: bool) -> Result<SyncState, String> {
    let _guard = lock();
    let mut state = load_state(data_dir);
    state.enabled = enabled;
    save_state(data_dir, &state)?;
    if !enabled {
        let _ = std::fs::remove_file(data_dir.join(PENDING_FILE));
    }
    Ok(state)
}

/// A fetched candidate awaiting review: the overlay document that
/// *would* be written, plus the diff computed at preview time.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPreview {
    pub preview_id: String,
    pub fetched_at: String,
    pub source_url: String,
    pub overlay: CatalogFile,
    pub diff: Value,
    #[serde(default)]
    pub warnings: Vec<String>,
}

pub fn load_pending(data_dir: &Path) -> Option<PendingPreview> {
    let path = data_dir.join(PENDING_FILE);
    match crate::read_regular_file_to_string(&path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(pending) => Some(pending),
            Err(e) => {
                crate::quarantine_corrupt_state(&path, &e.to_string());
                None
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "free catalog pending preview unreadable");
            None
        }
    }
}

/// Stable id for a candidate overlay: applying requires the id from
/// the preview the operator actually saw.
fn preview_id(overlay: &CatalogFile) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(overlay).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

// ---------------------------------------------------------------------------
// mnfst document -> overlay conversion (pure; fixture-tested, no network)
// ---------------------------------------------------------------------------

/// mnfst display name -> catalog provider id. Ported from
/// `tools/free-catalog/generate.py` (`MNFST_IDS`); keep the two in sync.
const MNFST_IDS: &[(&str, &str)] = &[
    ("Aion Labs", "aion"),
    ("Cohere", "cohere"),
    ("Google Gemini", "gemini"),
    ("Z AI (Zhipu AI)", "zai"),
    ("AxForge", "axforge"),
    ("CLōD", "clod"),
    ("Cloudflare Workers AI", "cloudflare-ai"),
    ("Gonka Broker", "gonka-broker"),
    ("Groq", "groq"),
    ("Inpherio", "inpherio"),
    // mnfst's Kilo model list matches the TS `kilocode` rows.
    ("Kilo Code", "kilocode"),
    ("LLM7.io", "llm7"),
    ("ModelScope", "modelscope"),
    ("NVIDIA NIM", "nvidia"),
    ("OpenRouter", "openrouter"),
    ("OVHcloud AI Endpoints", "ovhcloud"),
    ("Runcrate", "runcrate"),
    ("SiliconFlow", "siliconflow-cn"),
    ("Vaaya", "vaaya"),
];

/// Providers mnfst documents as answering without any key.
const MNFST_KEYLESS: &[&str] = &["kilocode", "llm7", "ovhcloud"];

/// Signup gates mnfst states in prose (TS gates vocabulary).
fn mnfst_gates(provider_id: &str) -> Vec<String> {
    let gates: &[&str] = match provider_id {
        "aion" | "axforge" => &["card"],
        "gonka-broker" => &["phone"],
        "modelscope" | "siliconflow-cn" => &["kyc", "region"],
        "vaaya" => &["github-account"],
        "inpherio" => &["email-2fa"],
        _ => &[],
    };
    gates.iter().map(|g| g.to_string()).collect()
}

/// Slug for a provider mnfst added after the baseline was generated:
/// lowercase ASCII alphanumerics joined by single hyphens.
fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

pub(crate) fn provider_id_for(name: &str) -> String {
    MNFST_IDS
        .iter()
        .find(|(display, _)| *display == name)
        .map(|(_, id)| id.to_string())
        .unwrap_or_else(|| slugify(name))
}

/// `'128K' -> 128000`, `'1M' -> 1000000`, `'Varies'/'—' -> None`.
/// Port of `parse_size` in generate.py.
fn parse_size(value: Option<&Value>) -> Option<u64> {
    let text = value.and_then(Value::as_str)?.trim().replace(',', "");
    let (digits, mult) = if let Some(stripped) = text.strip_suffix(['K', 'k']) {
        (stripped, 1_000f64)
    } else if let Some(stripped) = text.strip_suffix(['M', 'm']) {
        (stripped, 1_000_000f64)
    } else {
        (text.as_str(), 1f64)
    };
    let number: f64 = digits.trim().parse().ok()?;
    if number < 0.0 {
        return None;
    }
    Some((number * mult) as u64)
}

/// First `<number>[K] <unit>` occurrence in a rate-limit string,
/// case-insensitive. Port of the regex table in `parse_rate_limit`.
fn rate_number(text: &str, unit: &str) -> Option<u64> {
    let lower = text.to_lowercase();
    let unit = unit.to_lowercase();
    let mut search_from = 0;
    while let Some(pos) = lower[search_from..].find(&unit) {
        let unit_start = search_from + pos;
        // Walk back over spaces and an optional K suffix to the number.
        let before = lower[..unit_start].trim_end();
        let (before, mult) = match before.strip_suffix('k') {
            Some(stripped) => (stripped.trim_end(), 1_000f64),
            None => (before, 1f64),
        };
        let digits: String = before
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if let Ok(number) = digits.parse::<f64>() {
            // The unit must be a whole word-ish token ("RPM" inside a
            // longer word is not a rate limit).
            let after = lower[unit_start + unit.len()..].chars().next();
            if after.is_none_or(|c| !c.is_ascii_alphanumeric()) {
                return Some((number * mult) as u64);
            }
        }
        search_from = unit_start + unit.len();
    }
    None
}

/// Best-effort numeric hints from a human rate-limit string; the raw
/// string always rides along. Unparseable stays absent, never guessed.
pub fn parse_rate_limit(raw: Option<&str>) -> QuotaHint {
    let mut hint = QuotaHint::default();
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return hint;
    };
    if raw == "—" || raw == "-" {
        return hint;
    }
    hint.raw = Some(raw.to_string());
    if raw.eq_ignore_ascii_case("not published") {
        hint.uncertain = true;
        return hint;
    }
    let text = raw.replace(',', "");
    hint.rpm = rate_number(&text, "RPM");
    hint.rpd = rate_number(&text, "RPD");
    hint.tpm = rate_number(&text, "TPM");
    hint.tpd = rate_number(&text, "TPD");
    hint.neurons_per_day = rate_number(&text, "neurons/day");
    hint.rph = rate_number(&text, "req/hr").or_else(|| rate_number(&text, "requests/hour"));
    if let Some(monthly) = rate_number(&text, "tokens/30 days") {
        hint.monthly_tokens = Some(monthly);
    } else if text.to_lowercase().contains("tokens/month") {
        // `~6M tokens/month`: rate_number sees the M as part of the
        // number token only via the K rule, so parse the M form here.
        let lower = text.to_lowercase();
        if let Some(pos) = lower.find("tokens/month") {
            let before = lower[..pos].trim_end().trim_start_matches('~').trim_end();
            let (before, mult) = match before.strip_suffix('m') {
                Some(stripped) => (stripped.trim_end(), 1_000_000f64),
                None => match before.strip_suffix('k') {
                    Some(stripped) => (stripped.trim_end(), 1_000f64),
                    None => (before, 1f64),
                },
            };
            let digits: String = before
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(number) = digits.parse::<f64>() {
                hint.monthly_tokens = Some((number * mult) as u64);
                hint.uncertain = true;
            }
        }
    }
    if text.to_lowercase().contains("shared") {
        hint.shared_pool = true;
    }
    hint
}

fn modalities_of(modality: &str) -> Vec<String> {
    let text = modality.to_lowercase();
    let mut out = Vec::new();
    if text.contains("text") || text.contains("llm") || text.contains("code") || text.contains("reasoning") {
        out.push("text".to_string());
    }
    if text.contains("image") || text.contains("vision") || text.contains("multimodal") || text.contains("mllm") {
        out.push("image".to_string());
    }
    if text.contains("audio") {
        out.push("audio".to_string());
    }
    if text.contains("video") {
        out.push("video".to_string());
    }
    if text.contains("embedding") {
        out.push("embeddings".to_string());
    }
    out
}

fn http_url(value: Option<&Value>) -> Option<String> {
    let url = value.and_then(Value::as_str)?.trim();
    if url.starts_with("https://") || url.starts_with("http://") {
        Some(url.to_string())
    } else {
        None
    }
}

fn valid_iso_date(value: Option<&Value>) -> Option<String> {
    let date = value.and_then(Value::as_str)?.trim();
    // Accept a full timestamp by keeping its date part.
    let date = date.get(..10).unwrap_or(date);
    iso_date_to_days(date).map(|_| date.to_string())
}

/// Is `candidate` strictly newer data than `existing` (ISO dates)?
/// Unknown candidate date is never newer; unknown existing loses.
fn is_newer(candidate: Option<&str>, existing: Option<&str>) -> bool {
    match (candidate.and_then(iso_date_to_days), existing.and_then(iso_date_to_days)) {
        (Some(c), Some(e)) => c > e,
        (Some(_), None) => true,
        _ => false,
    }
}

/// Convert a fetched mnfst `data.json` (+ optional `sources.json`
/// evidence) into a candidate overlay document. Pure and total:
/// malformed input is an `Err` naming the problem, and the caller
/// keeps the last good overlay.
///
/// `baseline`/`previous_overlay` drive the enrich-only and
/// retire-with-provenance rules described in the module docs.
pub fn build_overlay(
    data: &Value,
    sources: Option<&Value>,
    baseline: &CatalogFile,
    previous_overlay: Option<&CatalogFile>,
    fetched_at: &str,
) -> Result<(CatalogFile, Vec<String>), String> {
    let mut warnings = Vec::new();
    let entries = data
        .get("providers")
        .and_then(Value::as_array)
        .ok_or("mnfst data.json: no providers array")?;
    if entries.is_empty() || entries.len() > MAX_PROVIDERS {
        return Err(format!(
            "mnfst data.json: implausible provider count {} (expected 1..={MAX_PROVIDERS})",
            entries.len()
        ));
    }
    let updated = valid_iso_date(data.get("lastUpdated"));
    if updated.is_none() {
        warnings.push("mnfst data.json has no usable lastUpdated; entries enrich only".into());
    }

    // Evidence URLs from sources.json, keyed like generate.py.
    let mut evidence_by_provider: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut evidence_by_model: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    if let Some(facts) = sources.and_then(|s| s.get("sources")).and_then(Value::as_array) {
        for fact in facts {
            let (Some(name), Some(url)) = (
                fact.get("provider").and_then(Value::as_str),
                http_url(fact.get("url")),
            ) else {
                continue;
            };
            let pid = provider_id_for(name);
            match fact.get("model").and_then(Value::as_str) {
                Some(model) => {
                    let list = evidence_by_model.entry((pid, model.to_string())).or_default();
                    if !list.contains(&url) {
                        list.push(url);
                    }
                }
                None => {
                    let list = evidence_by_provider.entry(pid).or_default();
                    if !list.contains(&url) {
                        list.push(url);
                    }
                }
            }
        }
    }

    let baseline_by_id: BTreeMap<&str, &CatalogProvider> =
        baseline.providers.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut providers: Vec<CatalogProvider> = Vec::new();
    let mut seen_providers: BTreeSet<String> = BTreeSet::new();
    let mut model_count = 0usize;
    for entry in entries {
        let Some(name) = entry.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()) else {
            warnings.push("mnfst provider without a name skipped".into());
            continue;
        };
        let pid = provider_id_for(name);
        if pid.is_empty() || !seen_providers.insert(pid.clone()) {
            warnings.push(format!("mnfst provider {name:?} skipped (empty/duplicate id {pid:?})"));
            continue;
        }
        let base = baseline_by_id.get(pid.as_str()).copied();
        let newer_than_baseline = base.is_none()
            || is_newer(updated.as_deref(), base.and_then(|b| b.last_seen.as_deref()));
        let keyless = MNFST_KEYLESS.contains(&pid.as_str());

        let mnfst_base_url = http_url(entry.get("baseUrl"))
            .filter(|_| newer_than_baseline || base.is_none_or(|b| b.base_url.is_none()));
        let mut provider = CatalogProvider {
            id: pid.clone(),
            // Enrich-only entries leave name empty so the merge keeps
            // the baseline's; new/newer entries state mnfst's name.
            name: if newer_than_baseline { name.to_string() } else { String::new() },
            signup_url: http_url(entry.get("url"))
                .filter(|_| newer_than_baseline || base.is_none_or(|b| b.signup_url.is_none())),
            base_url: mnfst_base_url.clone(),
            // Discovery (real fetch path) restates this with the
            // trust-order winner; the fixture path still vouches
            // honestly for the mnfst-stated URL.
            base_url_provenance: mnfst_base_url.as_ref().map(|url| BaseUrlProvenance {
                source: SOURCE_ID.to_string(),
                confidence: "low".to_string(),
                verified_at: None,
                kind: free_catalog_discovery::normalise(url)
                    .map(|(_, kind)| kind)
                    .unwrap_or_else(|| "api-root".to_string()),
                evidence_url: Some(SOURCE_URL.to_string()),
                probe: None,
                alternates: Vec::new(),
            }),
            auth_type: if base.is_some() && !newer_than_baseline {
                "unknown".to_string() // omit: merge keeps baseline auth
            } else if keyless {
                "none".to_string()
            } else {
                "api-key".to_string()
            },
            description: entry
                .get("description")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|d| !d.is_empty())
                .filter(|_| newer_than_baseline || base.is_none_or(|b| b.description.is_none()))
                .map(str::to_string),
            gates: if base.is_none_or(|b| b.gates.is_empty()) {
                mnfst_gates(&pid)
            } else {
                Vec::new() // stated gates replace; never shrink baseline's
            },
            evidence_urls: evidence_by_provider.get(&pid).cloned().unwrap_or_default(),
            source: None, // additive via `sources`; never steals provenance
            sources: vec![SOURCE_ID.to_string()],
            first_seen: if base.is_none() { updated.clone() } else { None },
            last_seen: updated
                .clone()
                .filter(|_| is_newer(updated.as_deref(), base.and_then(|b| b.last_seen.as_deref())) || base.is_none()),
            provenance: "synced".to_string(),
            ..Default::default()
        };

        let baseline_models: BTreeMap<&str, &CatalogModel> = base
            .map(|b| b.models.iter().map(|m| (m.id.as_str(), m)).collect())
            .unwrap_or_default();
        let mut seen_models: BTreeSet<String> = BTreeSet::new();
        for model_entry in entry.get("models").and_then(Value::as_array).into_iter().flatten() {
            let Some(model_id) = model_entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                // "+ 55 more models" style rows: a count, not a model.
                continue;
            };
            if !seen_models.insert(model_id.to_string()) {
                continue;
            }
            model_count += 1;
            if model_count > MAX_MODELS {
                return Err(format!("mnfst data.json: implausible model count (>{MAX_MODELS})"));
            }
            let base_model = baseline_models.get(model_id).copied();
            // Status/category are only restated when mnfst's data is
            // newer than the baseline entry's; otherwise this model
            // enriches and a trial/credits badge (or a retirement)
            // from the baseline stands.
            let restate = base_model.is_none()
                || is_newer(updated.as_deref(), base_model.and_then(|m| m.last_seen.as_deref()));
            let modality = model_entry.get("modality").and_then(Value::as_str).unwrap_or("");
            let quota = parse_rate_limit(model_entry.get("rateLimit").and_then(Value::as_str));
            let category = if keyless { "keyless" } else { "permanent" };
            provider.models.push(CatalogModel {
                id: model_id.to_string(),
                display_name: model_entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .unwrap_or(model_id)
                    .to_string(),
                category: restate.then(|| category.to_string()),
                free_type: restate.then(|| {
                    if keyless { "keyless".to_string() } else { "permanent-free".to_string() }
                }),
                status: if restate { "active".to_string() } else { "unknown".to_string() },
                context: parse_size(model_entry.get("context")),
                max_output: parse_size(model_entry.get("maxOutput")),
                modalities: modalities_of(modality),
                vision: (modality.to_lowercase().contains("vision")
                    || modality.to_lowercase().contains("image"))
                .then_some(true),
                thinking: modality.to_lowercase().contains("reasoning").then_some(true),
                pool_key: quota.shared_pool.then(|| pid.clone()),
                quota_hint: quota,
                gates: if base_model.is_none_or(|m| m.gates.is_empty()) {
                    mnfst_gates(&pid)
                } else {
                    Vec::new()
                },
                evidence_urls: evidence_by_model
                    .get(&(pid.clone(), model_id.to_string()))
                    .cloned()
                    .unwrap_or_default(),
                source: None,
                sources: vec![SOURCE_ID.to_string()],
                first_seen: if base_model.is_none() { updated.clone() } else { None },
                last_seen: updated.clone().filter(|_| {
                    base_model.is_none()
                        || is_newer(updated.as_deref(), base_model.and_then(|m| m.last_seen.as_deref()))
                }),
                ..Default::default()
            });
        }
        providers.push(provider);
    }
    if providers.is_empty() || model_count == 0 {
        return Err("mnfst data.json: no usable providers/models".into());
    }

    // Retire-with-provenance: models that existed only via the previous
    // overlay and are no longer listed stay visible as discontinued.
    // Baseline-claimed models are left to the baseline (diff reports
    // them as removedFromSource instead).
    if let Some(previous) = previous_overlay {
        let current: BTreeMap<String, BTreeSet<String>> = providers
            .iter()
            .map(|p| (p.id.clone(), p.models.iter().map(|m| m.id.clone()).collect()))
            .collect();
        for prev_provider in &previous.providers {
            let base = baseline_by_id.get(prev_provider.id.as_str()).copied();
            for prev_model in &prev_provider.models {
                if prev_model.status == "discontinued" {
                    // Carry prior retirements forward so they do not
                    // silently vanish on the next sync either.
                    if current
                        .get(&prev_provider.id)
                        .is_none_or(|models| !models.contains(&prev_model.id))
                    {
                        push_model(&mut providers, prev_provider, prev_model.clone());
                    }
                    continue;
                }
                let still_listed = current
                    .get(&prev_provider.id)
                    .is_some_and(|models| models.contains(&prev_model.id));
                let in_baseline = base.is_some_and(|b| b.models.iter().any(|m| m.id == prev_model.id));
                if !still_listed && !in_baseline {
                    let mut retired = prev_model.clone();
                    retired.status = "discontinued".to_string();
                    retired.category = None;
                    retired.disabled_by = Some(DisabledBy {
                        source: SOURCE_ID.to_string(),
                        reason: Some("no longer listed by mnfst/awesome-free-llm-apis".into()),
                        at: updated.clone().or_else(|| Some(fetched_at.to_string())),
                    });
                    push_model(&mut providers, prev_provider, retired);
                }
            }
        }
    }

    let overlay = CatalogFile {
        schema_version: 1,
        generated_at: updated.clone(),
        fetched_at: Some(fetched_at.to_string()),
        sources: vec![CatalogSource {
            id: SOURCE_ID.to_string(),
            name: SOURCE_NAME.to_string(),
            url: Some(SOURCE_URL.to_string()),
            license: Some(SOURCE_LICENSE.to_string()),
            curated_at: updated,
            models: model_count,
        }],
        providers,
        tombstones: Vec::new(),
        model_tombstones: Vec::new(),
    };
    Ok((overlay, warnings))
}

fn push_model(providers: &mut Vec<CatalogProvider>, prev_provider: &CatalogProvider, model: CatalogModel) {
    match providers.iter_mut().find(|p| p.id == prev_provider.id) {
        Some(existing) => {
            if !existing.models.iter().any(|m| m.id == model.id) {
                existing.models.push(model);
            }
        }
        None => {
            let mut provider = prev_provider.clone();
            provider.models = vec![model];
            provider.provenance = "synced".to_string();
            providers.push(provider);
        }
    }
}

// ---------------------------------------------------------------------------
// Diff: currently merged catalog vs merged-with-candidate
// ---------------------------------------------------------------------------

/// Meaningful part of a base-URL provenance record. Re-probing the
/// same endpoint refreshes `verifiedAt` (and may restate evidence /
/// alternates) on every sync; counting that as a provider change made
/// a routine sync report 111 of ~123 providers changed. Only who
/// vouches, how strongly, what kind, and the probe outcome are diff.
fn provenance_meaning(value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    json!({
        "source": value.get("source").cloned().unwrap_or(Value::Null),
        "confidence": value.get("confidence").cloned().unwrap_or(Value::Null),
        "kind": value.get("kind").cloned().unwrap_or(Value::Null),
        "probeOutcome": value
            .pointer("/probe/outcome")
            .cloned()
            .unwrap_or(Value::Null),
    })
}

fn field_changes(before: &Value, after: &Value, fields: &[&str]) -> Vec<Value> {
    let mut changes = Vec::new();
    for field in fields {
        let from = before.get(field).cloned().unwrap_or(Value::Null);
        let to = after.get(field).cloned().unwrap_or(Value::Null);
        let meaningful = if *field == "baseUrlProvenance" {
            provenance_meaning(&from) != provenance_meaning(&to)
        } else {
            from != to
        };
        if meaningful {
            changes.push(json!({"field": field, "from": from, "to": to}));
        }
    }
    changes
}

const PROVIDER_DIFF_FIELDS: &[&str] = &[
    "name", "category", "categories", "signupUrl", "baseUrl", "baseUrlProvenance",
    "anonymousApiKey", "authType", "tos", "tosReason", "tosEvidenceUrl", "status",
];
const MODEL_DIFF_FIELDS: &[&str] = &[
    "displayName", "category", "freeType", "status", "context", "maxOutput", "modalities",
    "quotaHint", "poolKey", "disabledBy",
];

/// Diff the merged catalog before/after applying `candidate`, honouring
/// local overrides in both (so the preview shows the *effective*
/// change, and entries a local tombstone masks are flagged instead of
/// promised). `removedFromSource` lists mnfst-sourced baseline/overlay
/// models the candidate no longer lists but does not retire.
pub fn diff_catalog(
    baseline: &CatalogFile,
    current_overlay: Option<&CatalogFile>,
    candidate: &CatalogFile,
    local: Option<&CatalogFile>,
) -> Value {
    let before = merge(baseline, current_overlay, local);
    let after = merge(baseline, Some(candidate), local);
    let local_tombstones: BTreeSet<&str> =
        local.map(|l| l.tombstones.iter().map(String::as_str).collect()).unwrap_or_default();
    let local_model_tombstones: BTreeSet<&str> = local
        .map(|l| l.model_tombstones.iter().map(String::as_str).collect())
        .unwrap_or_default();

    let before_by_id: BTreeMap<&str, &CatalogProvider> =
        before.providers.iter().map(|p| (p.id.as_str(), p)).collect();
    let after_by_id: BTreeMap<&str, &CatalogProvider> =
        after.providers.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut providers_added = Vec::new();
    let mut providers_changed = Vec::new();
    let mut models_added = Vec::new();
    let mut models_changed = Vec::new();
    let mut models_retired = Vec::new();
    let mut masked_by_local = Vec::new();
    let mut metadata_only_providers = 0usize;

    for provider in &after.providers {
        match before_by_id.get(provider.id.as_str()) {
            None => providers_added.push(json!({
                "providerId": provider.id,
                "providerName": provider.name,
                "category": provider.category,
                "categories": provider.categories,
                "modelCount": provider.models.len(),
                "provenance": provider.provenance,
            })),
            Some(previous) => {
                let changes = field_changes(
                    &serde_json::to_value(previous).unwrap_or_default(),
                    &serde_json::to_value(provider).unwrap_or_default(),
                    PROVIDER_DIFF_FIELDS,
                );
                if !changes.is_empty() {
                    providers_changed.push(json!({
                        "providerId": provider.id,
                        "providerName": provider.name,
                        "category": provider.category,
                        "changes": changes,
                    }));
                } else if previous.provenance != provider.provenance
                    || previous.base_url_provenance != provider.base_url_provenance
                {
                    // Layer label / re-verification timestamp churn only:
                    // real bookkeeping, not a provider change to review.
                    metadata_only_providers += 1;
                }
            }
        }
        let previous_models: BTreeMap<&str, &CatalogModel> = before_by_id
            .get(provider.id.as_str())
            .map(|p| p.models.iter().map(|m| (m.id.as_str(), m)).collect())
            .unwrap_or_default();
        for model in &provider.models {
            match previous_models.get(model.id.as_str()) {
                None => models_added.push(json!({
                    "providerId": provider.id,
                    "providerName": provider.name,
                    "modelId": model.id,
                    "displayName": model.display_name,
                    "category": model.category,
                    "status": model.status,
                })),
                Some(previous) => {
                    let changes = field_changes(
                        &serde_json::to_value(previous).unwrap_or_default(),
                        &serde_json::to_value(model).unwrap_or_default(),
                        MODEL_DIFF_FIELDS,
                    );
                    if !changes.is_empty() {
                        let entry = json!({
                            "providerId": provider.id,
                            "providerName": provider.name,
                            "modelId": model.id,
                            "displayName": model.display_name,
                            "category": model.category,
                            "status": model.status,
                            "changes": changes,
                        });
                        if previous.status != "discontinued" && model.status == "discontinued" {
                            models_retired.push(entry);
                        } else {
                            models_changed.push(entry);
                        }
                    }
                }
            }
        }
    }

    // Candidate entries the local layer hides: sync cannot resurrect
    // them, and the preview must say so rather than count them as adds.
    for provider in &candidate.providers {
        if local_tombstones.contains(provider.id.as_str())
            && !after_by_id.contains_key(provider.id.as_str())
        {
            masked_by_local.push(json!({
                "providerId": provider.id,
                "providerName": provider.name,
                "modelId": null,
                "reason": "local tombstone",
            }));
            continue;
        }
        for model in &provider.models {
            let key = format!("{}/{}", provider.id, model.id);
            if local_model_tombstones.contains(key.as_str()) {
                masked_by_local.push(json!({
                    "providerId": provider.id,
                    "providerName": provider.name,
                    "modelId": model.id,
                    "reason": "local model tombstone",
                }));
            }
        }
    }

    // mnfst-sourced models the candidate no longer lists. Retired ones
    // (overlay-only) already appear in modelsRetired; baseline-claimed
    // ones stay, reported here so the operator sees the source drift.
    let candidate_models: BTreeSet<(String, String)> = candidate
        .providers
        .iter()
        .flat_map(|p| p.models.iter().map(move |m| (p.id.clone(), m.id.clone())))
        .collect();
    let mut removed_from_source = Vec::new();
    for provider in &before.providers {
        for model in &provider.models {
            let mnfst_sourced = model.sources.iter().any(|s| s == SOURCE_ID)
                || model.source.as_deref() == Some(SOURCE_ID);
            if mnfst_sourced
                && model.status == "active"
                && !candidate_models.contains(&(provider.id.clone(), model.id.clone()))
            {
                removed_from_source.push(json!({
                    "providerId": provider.id,
                    "providerName": provider.name,
                    "modelId": model.id,
                    "displayName": model.display_name,
                    "category": model.category,
                    "retired": after_by_id
                        .get(provider.id.as_str())
                        .and_then(|p| p.models.iter().find(|m| m.id == model.id))
                        .is_some_and(|m| m.status == "discontinued"),
                }));
            }
        }
    }

    // Diff sanity: a sync that rewrites most of the catalog at once
    // is either a source-format break or a counting bug until proven
    // otherwise. Flag it so the dashboard holds auto-apply and the
    // operator reviews instead of rubber-stamping 111 changes.
    let catalog_providers = before.providers.len();
    let catalog_models: usize = before.providers.iter().map(|p| p.models.len()).sum();
    let sanity_warning = if catalog_providers >= 20
        && providers_changed.len() * 2 > catalog_providers
    {
        Some(format!(
            "implausible diff: {} of {} providers changed in one sync; review before applying",
            providers_changed.len(),
            catalog_providers
        ))
    } else if catalog_models >= 40
        && (models_retired.len() * 2 > catalog_models
            || models_changed.len() * 2 > catalog_models
            || models_added.len() * 2 > catalog_models)
    {
        Some(format!(
            "implausible diff: {} added, {} changed, {} retired of {} catalog models in one sync; review before applying",
            models_added.len(),
            models_changed.len(),
            models_retired.len(),
            catalog_models
        ))
    } else if catalog_providers >= 20 && providers_added.len() * 2 > catalog_providers {
        Some(format!(
            "implausible diff: {} providers added to a {}-provider catalog in one sync; review before applying",
            providers_added.len(),
            catalog_providers
        ))
    } else {
        None
    };
    let counts = json!({
        "providersAdded": providers_added.len(),
        "providersChanged": providers_changed.len(),
        "providersMetadataOnly": metadata_only_providers,
        "modelsAdded": models_added.len(),
        "modelsChanged": models_changed.len(),
        "modelsRetired": models_retired.len(),
        "removedFromSource": removed_from_source.len(),
        "maskedByLocal": masked_by_local.len(),
    });
    let truncated = [
        &providers_added, &providers_changed, &models_added, &models_changed,
        &models_retired, &removed_from_source, &masked_by_local,
    ]
    .iter()
    .any(|list| list.len() > MAX_DIFF_ENTRIES);
    let cap = |mut list: Vec<Value>| {
        list.truncate(MAX_DIFF_ENTRIES);
        list
    };
    json!({
        "counts": counts,
        "sanity": {
            "catalogProviders": catalog_providers,
            "catalogModels": catalog_models,
            "metadataOnlyProviders": metadata_only_providers,
            "warning": sanity_warning,
        },
        "truncated": truncated,
        "providersAdded": cap(providers_added),
        "providersChanged": cap(providers_changed),
        "modelsAdded": cap(models_added),
        "modelsChanged": cap(models_changed),
        "modelsRetired": cap(models_retired),
        "removedFromSource": cap(removed_from_source),
        "maskedByLocal": cap(masked_by_local),
    })
}


/// Fold discovery verdicts (+ ToS-avoid reasons) into the candidate
/// overlay. Entries are partial providers (endpoint fields only); the
/// read-time merge layers them over baseline models. Rules:
/// * local tombstones and local base-URL overrides are left alone
///   (local always wins; nothing to preview for them);
/// * a verdict identical to the currently effective endpoint carries
///   the effective provenance forward verbatim, so a daily re-probe
///   does not churn the diff with a fresh `verifiedAt` alone — a
///   changed root/source/confidence/probe outcome does appear;
/// * a provider no source vouches for anymore is reported as a
///   warning (the overlay cannot unset a baseline URL, so the
///   catalogued endpoint stays and the operator sees the drift).
fn apply_discovery_to_overlay(
    overlay: &mut CatalogFile,
    baseline: &CatalogFile,
    current_overlay: Option<&CatalogFile>,
    local: Option<&CatalogFile>,
    discoveries: &BTreeMap<String, Discovery>,
    report_vanished: bool,
) -> Vec<String> {
    let mut warnings = Vec::new();
    let effective = merge(baseline, current_overlay, local);
    let effective_by_id: BTreeMap<&str, &CatalogProvider> =
        effective.providers.iter().map(|p| (p.id.as_str(), p)).collect();
    let local_tombstones: BTreeSet<&str> =
        local.map(|l| l.tombstones.iter().map(String::as_str).collect()).unwrap_or_default();
    let local_base_urls: BTreeSet<&str> = local
        .map(|l| {
            l.providers
                .iter()
                .filter(|p| p.base_url.is_some())
                .map(|p| p.id.as_str())
                .collect()
        })
        .unwrap_or_default();

    fn overlay_entry<'a>(overlay: &'a mut CatalogFile, id: &str) -> &'a mut CatalogProvider {
        if let Some(pos) = overlay.providers.iter().position(|p| p.id == id) {
            return &mut overlay.providers[pos];
        }
        overlay.providers.push(CatalogProvider {
            id: id.to_string(),
            // Partial entry: "unknown" auth is the merge's omit marker.
            auth_type: "unknown".to_string(),
            status: "unknown".to_string(),
            provenance: "synced".to_string(),
            ..Default::default()
        });
        overlay.providers.last_mut().expect("just pushed")
    }

    for discovery in discoveries.values() {
        let id = discovery.provider_id.as_str();
        if local_tombstones.contains(id) || local_base_urls.contains(id) {
            continue;
        }
        let current = effective_by_id.get(id).copied();
        let unchanged = current.is_some_and(|c| {
            c.base_url == discovery.base_url
                && c.base_url_provenance.as_ref().is_some_and(|p| {
                    p.source == discovery.provenance.source
                        && p.confidence == discovery.provenance.confidence
                        && p.kind == discovery.provenance.kind
                        && p.probe.as_ref().map(|probe| &probe.outcome)
                            == discovery
                                .provenance
                                .probe
                                .as_ref()
                                .map(|probe| &probe.outcome)
                })
        });
        let entry = overlay_entry(overlay, id);
        if discovery.base_url.is_some() {
            entry.base_url = discovery.base_url.clone();
        }
        entry.base_url_provenance = Some(if unchanged {
            current
                .and_then(|c| c.base_url_provenance.clone())
                .unwrap_or_else(|| discovery.provenance.clone())
        } else {
            discovery.provenance.clone()
        });
        if let Some(anonymous) = &discovery.anonymous_api_key {
            entry.anonymous_api_key = Some(anonymous.clone());
            // A documented anonymous credential means no operator key
            // is required (AI Horde); correct a stale api-key auth.
            entry.auth_type = "none".to_string();
        }
        for source in ["ts-registry", "models.dev"] {
            if discovery.provenance.source == source
                && !entry.sources.iter().any(|s| s == source)
            {
                entry.sources.push(source.to_string());
            }
        }
    }

    // ToS-avoid reasons ride the same preview: a bare "avoid" tag
    // with no stated reason is a display bug, not a verdict.
    for provider in &effective.providers {
        if provider.tos.as_deref() != Some("avoid") || local_tombstones.contains(provider.id.as_str()) {
            continue;
        }
        if let Some((reason, evidence)) = free_catalog_discovery::tos_avoid_reason(&provider.id) {
            if provider.tos_reason.as_deref() != Some(reason) {
                let entry = overlay_entry(overlay, &provider.id);
                entry.tos_reason = Some(reason.to_string());
                entry.tos_evidence_url = Some(evidence.to_string());
            }
        }
    }

    if report_vanished {
        for provider in &effective.providers {
            let vouched = provider
                .base_url_provenance
                .as_ref()
                .is_some_and(|p| p.source != "manual");
            if vouched
                && provider.base_url.is_some()
                && !discoveries.contains_key(&provider.id)
                && !local_tombstones.contains(provider.id.as_str())
            {
                warnings.push(format!(
                    "base-URL discovery no longer finds an endpoint for '{}'; the catalogued {} stays until a source vouches again",
                    provider.id,
                    provider.base_url.as_deref().unwrap_or_default()
                ));
            }
        }
    }

    // Attribution for the discovery sources, beside mnfst.
    for (id, name, url, license) in [
        (
            "ts-registry",
            "OmniRoute (TypeScript) provider registry",
            "https://github.com/cheaper-inference/OmniRoute/tree/main/open-sse/config/providers/registry",
            "MIT",
        ),
        (
            "models.dev",
            "models.dev provider directory",
            free_catalog_discovery::MODELS_DEV_URL,
            "MIT",
        ),
    ] {
        if !overlay.sources.iter().any(|s| s.id == id) {
            overlay.sources.push(CatalogSource {
                id: id.to_string(),
                name: name.to_string(),
                url: Some(url.to_string()),
                license: Some(license.to_string()),
                curated_at: None,
                models: 0,
            });
        }
    }
    warnings
}

// ---------------------------------------------------------------------------
// Fetch + preview/apply orchestration
// ---------------------------------------------------------------------------

/// The `sources.json` sibling of a `data.json` URL, when derivable.
fn sources_url(data_url: &str) -> Option<String> {
    data_url.strip_suffix("data.json").map(|prefix| format!("{prefix}sources.json"))
}

/// Only https, or http to loopback (local mirror / tests): the sync
/// URL is operator-configured, but a typo must not turn the gateway
/// into a plaintext fetcher of arbitrary hosts.
pub fn validate_source_url(url: &str) -> Result<(), String> {
    if url.starts_with("https://") {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let host = rest.split(['/', ':', '?', '#']).next().unwrap_or("");
        if matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
            return Ok(());
        }
    }
    Err(format!(
        "free-catalog sync URL must be https (or http loopback for a local mirror): {url}"
    ))
}

async fn fetch_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .header(reqwest::header::USER_AGENT, concat!("omniroute-rust/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("fetch {url}: HTTP {}", response.status()));
    }
    let text = crate::upstream::executor::read_response_text_capped(response, MAX_BODY_BYTES)
        .await
        .map_err(|e| format!("fetch {url}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("{url}: invalid JSON: {e}"))
}

/// Fetch mnfst and stage a pending preview. Requires the opt-in.
/// On any failure the overlay and pending preview are left untouched
/// (offline-safe) and the error is recorded in the sync state.
pub async fn preview(data_dir: &Path, source_url: &str) -> Result<PendingPreview, String> {
    if !load_state(data_dir).enabled {
        return Err("free-catalog sync is off (opt-in required)".into());
    }
    validate_source_url(source_url)?;
    let result = fetch_and_stage(data_dir, source_url).await;
    let _guard = lock();
    let mut state = load_state(data_dir);
    // Re-check under the lock: the operator may have opted out while
    // the fetch was in flight; their stop wins over our staging.
    if !state.enabled {
        return Err("free-catalog sync was turned off during the fetch; preview discarded".into());
    }
    match &result {
        Ok(pending) => {
            let text = serde_json::to_string_pretty(pending).map_err(|e| e.to_string())?;
            write_atomic(&data_dir.join(PENDING_FILE), &text)?;
            state.last_preview_at = Some(pending.fetched_at.clone());
            state.last_error = None;
            state.last_error_at = None;
        }
        Err(error) => {
            state.last_error = Some(error.clone());
            state.last_error_at = Some(today_iso());
        }
    }
    if let Err(error) = save_state(data_dir, &state) {
        tracing::warn!(%error, "failed to persist free-catalog sync state");
    }
    result
}

async fn fetch_and_stage(data_dir: &Path, source_url: &str) -> Result<PendingPreview, String> {
    let client = crate::model_catalog::client_for(source_url);
    let data = fetch_json(&client, source_url).await?;
    // Evidence is enrichment: a sources.json failure warns, never
    // blocks the catalog update itself.
    let mut warnings = Vec::new();
    let sources = match sources_url(source_url) {
        Some(url) => match fetch_json(&client, &url).await {
            Ok(value) => Some(value),
            Err(error) => {
                warnings.push(format!("evidence file unavailable, continuing without it: {error}"));
                None
            }
        },
        None => None,
    };
    // Base-URL discovery rides this preview (same opt-in): verdicts
    // fold into the candidate overlay and appear in the diff.
    let current_overlay = load_layer(&data_dir.join(OVERLAY_FILE)).ok().flatten();
    let local = load_layer(&data_dir.join(LOCAL_FILE)).ok().flatten();
    let merged = merge(baseline(), current_overlay.as_ref(), local.as_ref());
    let (discoveries, discovery_warnings) =
        free_catalog_discovery::discover_all(&merged.providers, Some(&data), provider_id_for)
            .await;
    let report_vanished = discovery_warnings.is_empty();
    warnings.extend(discovery_warnings);
    stage_preview_with_discovery(
        data_dir,
        source_url,
        &data,
        sources.as_ref(),
        warnings,
        Some((&discoveries, report_vanished)),
    )
}

/// Stage a preview from already-fetched documents (the fixture seam:
/// tests drive this directly, no live fetch).
pub fn stage_preview(
    data_dir: &Path,
    source_url: &str,
    data: &Value,
    sources: Option<&Value>,
    warnings: Vec<String>,
) -> Result<PendingPreview, String> {
    stage_preview_with_discovery(data_dir, source_url, data, sources, warnings, None)
}

/// [`stage_preview`] plus base-URL discovery verdicts folded into the
/// candidate overlay before the diff is computed, so endpoint fills
/// and changes preview exactly like model changes.
pub fn stage_preview_with_discovery(
    data_dir: &Path,
    source_url: &str,
    data: &Value,
    sources: Option<&Value>,
    mut warnings: Vec<String>,
    discoveries: Option<(&BTreeMap<String, Discovery>, bool)>,
) -> Result<PendingPreview, String> {
    let current_overlay = load_layer(&data_dir.join(OVERLAY_FILE)).ok().flatten();
    let local = load_layer(&data_dir.join(LOCAL_FILE)).ok().flatten();
    let fetched_at = today_iso();
    let (mut overlay, build_warnings) =
        build_overlay(data, sources, baseline(), current_overlay.as_ref(), &fetched_at)?;
    warnings.extend(build_warnings);
    if let Some((discoveries, report_vanished)) = discoveries {
        warnings.extend(apply_discovery_to_overlay(
            &mut overlay,
            baseline(),
            current_overlay.as_ref(),
            local.as_ref(),
            discoveries,
            report_vanished,
        ));
    }
    let diff = diff_catalog(baseline(), current_overlay.as_ref(), &overlay, local.as_ref());
    Ok(PendingPreview {
        preview_id: preview_id(&overlay),
        fetched_at,
        source_url: source_url.to_string(),
        overlay,
        diff,
        warnings,
    })
}

/// Apply the pending preview the operator reviewed. The preview id
/// must match; a stale id (a newer preview staged since) is refused
/// so the applied diff is always the seen diff. Writes only the
/// overlay file — local overrides are never touched.
pub fn apply(data_dir: &Path, preview_id: &str) -> Result<PendingPreview, String> {
    let _guard = lock();
    let state = load_state(data_dir);
    if !state.enabled {
        return Err("free-catalog sync is off (opt-in required)".into());
    }
    let pending = load_pending(data_dir)
        .ok_or("no pending free-catalog sync preview; run a preview first")?;
    if pending.preview_id != preview_id {
        return Err(format!(
            "preview id mismatch (pending is {}); re-preview and review the current diff",
            pending.preview_id
        ));
    }
    let text = serde_json::to_string_pretty(&pending.overlay).map_err(|e| e.to_string())?;
    write_atomic(&data_dir.join(OVERLAY_FILE), &text)?;
    let _ = std::fs::remove_file(data_dir.join(PENDING_FILE));
    let mut state = state;
    state.last_applied_at = Some(today_iso());
    state.last_error = None;
    state.last_error_at = None;
    save_state(data_dir, &state)?;
    Ok(pending)
}

/// Drop the pending preview without applying it.
pub fn discard(data_dir: &Path, preview_id: Option<&str>) -> Result<bool, String> {
    let _guard = lock();
    if let Some(want) = preview_id {
        match load_pending(data_dir) {
            Some(pending) if pending.preview_id != want => {
                return Err(format!(
                    "preview id mismatch (pending is {})",
                    pending.preview_id
                ));
            }
            None => return Ok(false),
            _ => {}
        }
    }
    Ok(std::fs::remove_file(data_dir.join(PENDING_FILE)).is_ok())
}

/// Status document for `GET /v1/free-catalog/sync`. Reads only.
pub fn status(data_dir: &Path, source_url: &str) -> Value {
    let state = load_state(data_dir);
    let overlay = load_layer(&data_dir.join(OVERLAY_FILE)).ok().flatten();
    let pending = load_pending(data_dir);
    json!({
        "schemaVersion": 1,
        "enabled": state.enabled,
        "source": {
            "id": SOURCE_ID,
            "name": SOURCE_NAME,
            "url": SOURCE_URL,
            "license": SOURCE_LICENSE,
            "dataUrl": source_url,
        },
        "privacy": "GET-only; no prompts, credentials, config, or telemetry are sent",
        "hasOverlay": overlay.is_some(),
        "overlayGeneratedAt": overlay.as_ref().and_then(|o| o.generated_at.clone()),
        "overlayFetchedAt": overlay.as_ref().and_then(|o| o.fetched_at.clone()),
        "lastPreviewAt": state.last_preview_at,
        "lastAppliedAt": state.last_applied_at,
        "lastError": state.last_error,
        "lastErrorAt": state.last_error_at,
        "pending": pending.map(|p| json!({
            "previewId": p.preview_id,
            "fetchedAt": p.fetched_at,
            "generatedAt": p.overlay.generated_at,
            "counts": p.diff.get("counts").cloned().unwrap_or(Value::Null),
            "warnings": p.warnings,
        })),
    })
}

/// Background job: while opted in, stage a fresh preview at most daily
/// (never apply — the operator reviews the diff). Checks the persisted
/// opt-in hourly so toggling needs no restart; while off it fetches
/// nothing. Failures log and keep the last good overlay.
pub fn spawn_background(data_dir: std::path::PathBuf, source_url: String) {
    tokio::spawn(async move {
        loop {
            let state = load_state(&data_dir);
            if state.enabled && load_pending(&data_dir).is_none() {
                let today = today_iso();
                let stale = state
                    .last_preview_at
                    .as_deref()
                    .and_then(iso_date_to_days)
                    .zip(iso_date_to_days(&today))
                    .is_none_or(|(last, now)| now - last >= 1);
                if stale {
                    match preview(&data_dir, &source_url).await {
                        Ok(pending) => tracing::info!(
                            "free-catalog sync: preview {} staged ({} providers added, {} models added); awaiting operator apply",
                            pending.preview_id,
                            pending.diff["counts"]["providersAdded"],
                            pending.diff["counts"]["modelsAdded"]
                        ),
                        Err(error) => {
                            tracing::warn!("free-catalog sync preview failed: {error}")
                        }
                    }
                }
            }
            crate::sleep_wall(std::time::Duration::from_secs(3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn corrupt_sync_state_and_pending_are_quarantined() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(super::STATE_FILE), "garbage").unwrap();
        std::fs::write(dir.path().join(super::PENDING_FILE), "garbage").unwrap();
        assert!(!super::load_state(dir.path()).enabled);
        assert!(super::load_pending(dir.path()).is_none());
        let quarantined = std::fs::read_dir(dir.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".corrupt-")
            })
            .count();
        assert_eq!(quarantined, 2);
    }
    use super::*;
    use crate::free_catalog::merge;

    fn mnfst_fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/mnfst-data.json")).unwrap()
    }

    fn sources_fixture() -> Value {
        serde_json::from_str(include_str!("../tests/fixtures/mnfst-sources.json")).unwrap()
    }

    fn small_baseline() -> CatalogFile {
        serde_json::from_value(json!({
            "generatedAt": "2026-12-18",
            "providers": [
                {"id": "groq", "name": "Groq", "baseUrl": "https://api.groq.com/openai/v1",
                 "authType": "api-key", "lastSeen": "2026-12-16", "sources": ["ts-omniroute", "mnfst"],
                 "models": [
                    {"id": "openai/gpt-oss-120b", "displayName": "GPT-OSS 120B",
                     "category": "permanent", "status": "active", "lastSeen": "2026-12-16",
                     "sources": ["ts-omniroute", "mnfst"],
                     "quotaHint": {"monthlyTokens": 6000000, "rpm": 10}},
                    {"id": "retired-model", "category": null, "status": "discontinued",
                     "lastSeen": "2026-12-16", "sources": ["ts-omniroute"],
                     "disabledBy": {"source": "ts-omniroute", "reason": "dropped", "at": "2026-12-16"}}
                 ]},
                {"id": "trialco", "name": "TrialCo", "authType": "api-key",
                 "lastSeen": "2026-12-16", "sources": ["ts-omniroute"],
                 "models": [{"id": "t1", "category": "trial", "status": "active",
                             "lastSeen": "2026-12-16", "sources": ["ts-omniroute"]}]}
            ]
        }))
        .unwrap()
    }

    #[test]
    fn rate_limit_parsing_matches_generate_py() {
        let hint = parse_rate_limit(Some("15 RPM, 1K RPD, 8,000 TPM, 200K TPD"));
        assert_eq!(hint.rpm, Some(15));
        assert_eq!(hint.rpd, Some(1000));
        assert_eq!(hint.tpm, Some(8000));
        assert_eq!(hint.tpd, Some(200_000));
        assert_eq!(hint.raw.as_deref(), Some("15 RPM, 1K RPD, 8,000 TPM, 200K TPD"));

        let hint = parse_rate_limit(Some("10K neurons/day, shared across models"));
        assert_eq!(hint.neurons_per_day, Some(10_000));
        assert!(hint.shared_pool);

        assert_eq!(parse_rate_limit(Some("~6M tokens/month")).monthly_tokens, Some(6_000_000));
        assert!(parse_rate_limit(Some("~6M tokens/month")).uncertain);
        assert_eq!(parse_rate_limit(Some("30 req/hr")).rph, Some(30));
        assert!(parse_rate_limit(Some("Not published")).uncertain);
        assert_eq!(parse_rate_limit(Some("—")), QuotaHint::default());
        assert_eq!(parse_rate_limit(None), QuotaHint::default());
    }

    #[test]
    fn build_overlay_maps_ids_keyless_and_evidence() {
        let (overlay, warnings) = build_overlay(
            &mnfst_fixture(),
            Some(&sources_fixture()),
            &small_baseline(),
            None,
            "2026-12-20",
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(overlay.generated_at.as_deref(), Some("2026-12-19"));
        assert_eq!(overlay.fetched_at.as_deref(), Some("2026-12-20"));
        assert_eq!(overlay.sources[0].license.as_deref(), Some("CC0-1.0"));

        let groq = overlay.providers.iter().find(|p| p.id == "groq").unwrap();
        // mnfst 2026-12-19 is newer than baseline lastSeen 2026-12-16:
        // status/category restated, quota numbers stated.
        let model = groq.models.iter().find(|m| m.id == "openai/gpt-oss-120b").unwrap();
        assert_eq!(model.category.as_deref(), Some("permanent"));
        assert_eq!(model.status, "active");
        assert_eq!(model.context, Some(131_000));
        assert_eq!(model.quota_hint.rpm, Some(30));
        assert!(model.evidence_urls.iter().any(|u| u.contains("groq.com")));

        // New provider mnfst added after the baseline: slug id, full entry.
        let newco = overlay.providers.iter().find(|p| p.id == "newco-ai").unwrap();
        assert_eq!(newco.name, "NewCo AI");
        assert_eq!(newco.models[0].category.as_deref(), Some("permanent"));
        assert_eq!(newco.models[0].quota_hint.rpd, Some(1000));

        // Keyless provider keeps keyless category + no-auth.
        let llm7 = overlay.providers.iter().find(|p| p.id == "llm7").unwrap();
        assert_eq!(llm7.auth_type, "none");
        assert_eq!(llm7.models[0].category.as_deref(), Some("keyless"));
    }

    #[test]
    fn older_mnfst_enriches_only_and_never_resurrects_or_rebadges() {
        // Same fixture but dated before the baseline entries.
        let mut data = mnfst_fixture();
        data["lastUpdated"] = json!("2026-11-15");
        // Pretend mnfst also lists the retired model and the trial model.
        data["providers"][0]["models"].as_array_mut().unwrap().push(json!({
            "id": "retired-model", "name": "Retired", "context": "32K",
            "modality": "Text", "rateLimit": "5 RPM"
        }));
        data["providers"].as_array_mut().unwrap().push(json!({
            "name": "TrialCo", "url": "https://trial.example", "models": [
                {"id": "t1", "name": "T1", "context": "64K", "modality": "Text",
                 "rateLimit": "5 RPM"}]
        }));
        let baseline = small_baseline();
        let (overlay, _) = build_overlay(&data, None, &baseline, None, "2026-12-20").unwrap();
        let merged = merge(&baseline, Some(&overlay), None);
        let groq = merged.providers.iter().find(|p| p.id == "groq").unwrap();
        let retired = groq.models.iter().find(|m| m.id == "retired-model").unwrap();
        assert_eq!(retired.status, "discontinued", "older mnfst must not resurrect");
        assert_eq!(retired.context, Some(32_000), "enrichment still lands");
        let trialco = merged.providers.iter().find(|p| p.id == "trialco").unwrap();
        assert_eq!(
            trialco.models[0].category.as_deref(),
            Some("trial"),
            "older mnfst must not re-badge a trial as permanent"
        );
        assert_eq!(trialco.models[0].context, Some(64_000));
    }

    #[test]
    fn removed_overlay_only_model_retires_with_provenance() {
        let baseline = small_baseline();
        let (first, _) =
            build_overlay(&mnfst_fixture(), None, &baseline, None, "2026-12-20").unwrap();
        // Next mnfst drop: NewCo AI disappears entirely.
        let mut data = mnfst_fixture();
        data["lastUpdated"] = json!("2026-12-25");
        data["providers"].as_array_mut().unwrap().retain(|p| p["name"] != "NewCo AI");
        let (second, _) =
            build_overlay(&data, None, &baseline, Some(&first), "2026-12-26").unwrap();
        let merged = merge(&baseline, Some(&second), None);
        let newco = merged.providers.iter().find(|p| p.id == "newco-ai").unwrap();
        assert_eq!(newco.status, "discontinued");
        let model = &newco.models[0];
        assert_eq!(model.status, "discontinued");
        assert_eq!(model.disabled_by.as_ref().unwrap().source, "mnfst");
        // And it stays retired (carried forward) on a third sync.
        let (third, _) =
            build_overlay(&data, None, &baseline, Some(&second), "2026-12-27").unwrap();
        let merged = merge(&baseline, Some(&third), None);
        assert_eq!(
            merged.providers.iter().find(|p| p.id == "newco-ai").unwrap().status,
            "discontinued"
        );
    }

    #[test]
    fn diff_reports_adds_changes_and_local_masking() {
        let baseline = small_baseline();
        let (overlay, _) =
            build_overlay(&mnfst_fixture(), None, &baseline, None, "2026-12-20").unwrap();
        let local: CatalogFile = serde_json::from_value(json!({
            "tombstones": ["llm7"],
            "modelTombstones": ["groq/openai/gpt-oss-120b"],
            "providers": [{"id": "groq", "description": "operator note"}]
        }))
        .unwrap();
        let diff = diff_catalog(&baseline, None, &overlay, Some(&local));
        let counts = &diff["counts"];
        assert_eq!(counts["providersAdded"], 1, "{diff}"); // newco-ai; llm7 masked
        assert_eq!(counts["maskedByLocal"], 2, "{diff}");
        assert!(diff["modelsAdded"].as_array().unwrap().iter().any(|m| m["modelId"] == "newco-1"));
        // Local description survives in both merges, so it is not a diff.
        assert!(!diff["providersChanged"].as_array().unwrap().iter().any(|p| {
            p["changes"].as_array().unwrap().iter().any(|c| c["field"] == "description")
        }));
    }

    #[test]
    fn diff_ignores_provenance_churn_and_flags_implausible_mass_change() {
        // Pedro 2026-12-20: routine sync reported 111 providers changed
        // / 42 models. Discovery re-verifies every endpoint, so layer
        // provenance + verifiedAt churned for the whole catalog.
        let provider = |i: usize, verified_at: i64, base: &str| {
            json!({
                "id": format!("p{i}"), "name": format!("P{i}"),
                "baseUrl": base, "authType": "api-key",
                "baseUrlProvenance": {
                    "source": "models.dev", "confidence": "high",
                    "verifiedAt": verified_at, "kind": "api-root",
                    "evidenceUrl": "https://models.dev/api.json",
                    "probe": {"outcome": "verified-models", "status": 200}
                },
                "models": [{"id": "m1", "category": "permanent", "status": "active"}]
            })
        };
        let baseline: CatalogFile = serde_json::from_value(json!({
            "providers": (0..30).map(|i| provider(i, 100, "https://api.example.com/v1")).collect::<Vec<_>>()
        }))
        .unwrap();
        // Same endpoints, fresh verification timestamps only.
        let churn: CatalogFile = serde_json::from_value(json!({
            "providers": (0..30).map(|i| provider(i, 200, "https://api.example.com/v1")).collect::<Vec<_>>()
        }))
        .unwrap();
        let diff = diff_catalog(&baseline, None, &churn, None);
        assert_eq!(diff["counts"]["providersChanged"], 0, "{diff}");
        assert_eq!(diff["counts"]["providersMetadataOnly"], 30, "{diff}");
        assert!(diff["sanity"]["warning"].is_null(), "{diff}");

        // A real mass rewrite still shows, and sanity flags it for
        // review instead of auto-apply.
        let mass: CatalogFile = serde_json::from_value(json!({
            "providers": (0..30).map(|i| provider(i, 200, "https://other.example.com/v1")).collect::<Vec<_>>()
        }))
        .unwrap();
        let diff = diff_catalog(&baseline, None, &mass, None);
        assert_eq!(diff["counts"]["providersChanged"], 30, "{diff}");
        assert!(
            diff["sanity"]["warning"]
                .as_str()
                .is_some_and(|w| w.contains("30 of 30")),
            "{diff}"
        );
        // Catalog bodies outgrew the old 4 MiB cap (models.dev).
        assert!(MAX_BODY_BYTES >= 16 * 1024 * 1024);
    }

    #[test]
    fn malformed_documents_are_rejected_whole() {
        let baseline = small_baseline();
        for bad in [
            json!({}),
            json!({"providers": []}),
            json!({"providers": [{"name": "X", "models": []}]}),
            json!({"providers": "nope"}),
        ] {
            assert!(build_overlay(&bad, None, &baseline, None, "2026-12-20").is_err(), "{bad}");
        }
    }


    #[test]
    fn discovery_folds_into_overlay_diff_and_tos_reasons() {
        // Baseline: groq with an old root, duckduckgo-web avoid with
        // no reason yet.
        let mut baseline = small_baseline();
        baseline.providers.push(
            serde_json::from_value(json!({
                "id": "duckduckgo-web", "name": "DuckDuckGo AI Chat",
                "authType": "none", "tos": "avoid", "lastSeen": "2026-12-16",
                "models": [{"id": "gpt-5.4-mini", "category": "keyless",
                            "status": "active", "tos": "avoid"}]
            }))
            .unwrap(),
        );
        let (mut overlay, _) =
            build_overlay(&mnfst_fixture(), None, &baseline, None, "2026-12-20").unwrap();
        let provenance = |source: &str, kind: &str| BaseUrlProvenance {
            source: source.to_string(),
            confidence: "high".to_string(),
            verified_at: Some(1_700_000_000),
            kind: kind.to_string(),
            evidence_url: None,
            probe: None,
            alternates: Vec::new(),
        };
        let discoveries: BTreeMap<String, Discovery> = [
            (
                "groq".to_string(),
                Discovery {
                    provider_id: "groq".to_string(),
                    base_url: Some("https://api.groq.com/openai/v2".to_string()),
                    provenance: provenance("ts-registry", "api-root"),
                    anonymous_api_key: None,
                },
            ),
            (
                "duckduckgo-web".to_string(),
                Discovery {
                    provider_id: "duckduckgo-web".to_string(),
                    base_url: Some("https://duck.ai/duckchat/v1/chat".to_string()),
                    provenance: provenance("ts-registry", "executor"),
                    anonymous_api_key: None,
                },
            ),
        ]
        .into_iter()
        .collect();
        let warnings =
            apply_discovery_to_overlay(&mut overlay, &baseline, None, None, &discoveries, true);
        assert!(warnings.is_empty(), "{warnings:?}");

        let diff = diff_catalog(&baseline, None, &overlay, None);
        let changed = diff["providersChanged"].as_array().unwrap();
        let groq = changed.iter().find(|p| p["providerId"] == "groq").unwrap();
        assert!(
            groq["changes"].as_array().unwrap().iter().any(|c| {
                c["field"] == "baseUrl" && c["to"] == "https://api.groq.com/openai/v2"
            }),
            "{groq}"
        );
        let ddg = changed
            .iter()
            .find(|p| p["providerId"] == "duckduckgo-web")
            .unwrap();
        let fields: Vec<&str> = ddg["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["field"].as_str().unwrap())
            .collect();
        assert!(fields.contains(&"baseUrl"), "{ddg}");
        assert!(fields.contains(&"tosReason"), "{ddg}");
        assert!(fields.contains(&"tosEvidenceUrl"), "{ddg}");

        // Merged view carries the verdicts; local base-URL override
        // would have blocked the fold-in entirely.
        let merged = merge(&baseline, Some(&overlay), None);
        let ddg = merged.providers.iter().find(|p| p.id == "duckduckgo-web").unwrap();
        assert!(ddg.tos_reason.as_deref().unwrap().contains("Duck.ai"));
        assert_eq!(
            ddg.base_url_provenance.as_ref().map(|p| p.kind.as_str()),
            Some("executor")
        );
    }

    #[test]
    fn preview_apply_flow_requires_opt_in_and_matching_id() {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path();
        // Local overrides present from the start; sync must not touch them.
        let local_text = r#"{"tombstones":["llm7"],"providers":[{"id":"groq","description":"mine"}]}"#;
        std::fs::write(data_dir.join(LOCAL_FILE), local_text).unwrap();

        // Opt-in gate.
        assert!(stage_preview(data_dir, MNFST_DATA_URL, &mnfst_fixture(), None, vec![]).is_ok());
        assert!(apply(data_dir, "whatever").is_err(), "apply without opt-in/pending refused");

        set_enabled(data_dir, true).unwrap();
        let pending =
            stage_preview(data_dir, MNFST_DATA_URL, &mnfst_fixture(), None, vec![]).unwrap();
        std::fs::write(
            data_dir.join(PENDING_FILE),
            serde_json::to_string_pretty(&pending).unwrap(),
        )
        .unwrap();
        assert!(apply(data_dir, "stale-id").is_err(), "stale preview id refused");
        assert!(!data_dir.join(OVERLAY_FILE).exists(), "nothing applied yet");

        let applied = apply(data_dir, &pending.preview_id).unwrap();
        assert_eq!(applied.preview_id, pending.preview_id);
        assert!(data_dir.join(OVERLAY_FILE).exists());
        assert!(!data_dir.join(PENDING_FILE).exists(), "pending consumed");
        assert_eq!(
            std::fs::read_to_string(data_dir.join(LOCAL_FILE)).unwrap(),
            local_text,
            "local overrides byte-identical after sync"
        );
        // Merged view: local tombstone still hides llm7, local note wins.
        let merged = crate::free_catalog::merged_from_data_dir(data_dir);
        assert!(merged.providers.iter().all(|p| p.id != "llm7"));
        let groq = merged.providers.iter().find(|p| p.id == "groq").unwrap();
        assert_eq!(groq.description.as_deref(), Some("mine"));
        assert!(merged.providers.iter().any(|p| p.id == "newco-ai" && p.provenance == "synced"));

        // Opting out drops a staged preview.
        let pending =
            stage_preview(data_dir, MNFST_DATA_URL, &mnfst_fixture(), None, vec![]).unwrap();
        std::fs::write(
            data_dir.join(PENDING_FILE),
            serde_json::to_string_pretty(&pending).unwrap(),
        )
        .unwrap();
        set_enabled(data_dir, false).unwrap();
        assert!(!data_dir.join(PENDING_FILE).exists());
        assert!(apply(data_dir, &pending.preview_id).is_err());
    }

    #[test]
    fn source_url_validation() {
        assert!(validate_source_url(MNFST_DATA_URL).is_ok());
        assert!(validate_source_url("http://127.0.0.1:9999/data.json").is_ok());
        assert!(validate_source_url("http://example.com/data.json").is_err());
        assert!(validate_source_url("file:///etc/passwd").is_err());
        assert_eq!(
            sources_url(MNFST_DATA_URL).as_deref(),
            Some("https://raw.githubusercontent.com/mnfst/awesome-free-llm-apis/main/sources.json")
        );
    }
}
