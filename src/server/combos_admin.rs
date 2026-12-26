//! Runtime combo definitions + quota overrides (dashboard "Combos" and
//! "Provider quota" pages).
//!
//! Combos configured in `omniroute.toml` stay authoritative; entries created in
//! the dashboard are persisted to `$DATA_DIR/combos.json` and merged over them
//! (same pattern as provider connections). Quota overrides live in
//! `$DATA_DIR/quotas.json`: per-provider rpm/concurrency plus the optional
//! balance + cutoff the quota page displays.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// One structured member of a combo.
///
/// Upstream replaced the string spec syntax (`provider/model=weight`) with a
/// step object carrying per-target metadata — `comboStepMetaSchema` in
/// `src/shared/validation/schemas/combo.ts@v3.8.55` and `ComboModelStep` in
/// `src/lib/combos/steps.ts@v3.8.55`. The fork keeps both: `targets` when the
/// dashboard sends structured members, `providers`/`models` for existing config
/// and `omniroute.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComboTarget {
    /// `provider` or `provider/model`
    pub target: String,
    /// Strategy weight; `0` means "unset" (upstream default) and falls back to the
    /// weight parsed out of `target` when it carries an `=n` suffix.
    #[serde(default)]
    pub weight: f64,
    /// Shown on the combo row instead of the raw target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Not advertised through `/v1/models`; still routable when named directly.
    #[serde(default)]
    pub hidden: bool,
    /// Only tried when the previous failure was a quota / rate-limit exhaustion —
    /// `fallbackOnlyOnQuotaExhaustion`, `steps.ts@v3.8.55`.
    #[serde(default)]
    pub fallback_only_on_quota_exhaustion: bool,
    /// Active hours: the step is dropped while the local clock in `timezone` is
    /// outside every window (`targetSchedule.ts@v3.8.55`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<crate::router::schedule::TargetSchedule>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Per-step account pin: only this managed connection (by id, as in
    /// `GET /v1/provider-connections`) may serve this step. When the pinned
    /// connection is missing, disabled, cooling, busy past the queue wait,
    /// or out of quota, the step is skipped and the chain fails over to the
    /// next candidate — a sibling account of the same provider is never
    /// substituted. Absent/`null` = any account (smart selection).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "connectionId",
        alias = "account_id",
        alias = "accountId"
    )]
    pub connection_id: Option<String>,
    /// Per-step account subset: only these managed connections may serve
    /// this step, chosen among themselves by smart selection (cache
    /// affinity, quota headroom, load). Empty/absent = unrestricted (any
    /// account of the provider). Mutually exclusive with the single
    /// `connection_id` pin on the same step — setting both is rejected
    /// at write time so the effective restriction is never ambiguous.
    /// When every listed connection is missing, disabled, cooling, or
    /// out of quota, the step is skipped and the chain fails over; an
    /// account outside the subset is never substituted. On a nested
    /// step the innermost combo's subset wins over an outer step's; an
    /// outer pin/subset still intersects with an inner restriction of
    /// the other kind.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        alias = "allowedConnectionIds",
        alias = "allowed_account_ids",
        alias = "allowedAccountIds"
    )]
    pub allowed_connection_ids: Vec<String>,
}

/// Cap on one step's account subset; a longer list is a config mistake,
/// not a routing plan (the provider's whole pool is the unrestricted
/// spelling).
pub const MAX_ALLOWED_CONNECTION_IDS: usize = 64;

/// Step cap for one combo. Sanity bound only: real aggregator combos
/// imported from upstream carry hundreds of model steps, and dispatch is
/// already bounded by the global attempt budget, so a long chain costs
/// candidate-list building, not upstream fan-out.
pub const MAX_COMBO_TARGETS: usize = 1024;

pub const MAX_COMBO_TAGS: usize = 64;

pub const MAX_MANAGED_COMBOS: usize = 4096;

pub fn combo_member_ref(spec: &str) -> Option<String> {
    let spec = spec.trim();
    let spec = match spec.rsplit_once('=') {
        Some((head, suffix)) if suffix.trim().parse::<f64>().is_ok() => head.trim(),
        _ => spec,
    };
    let (bare, _) = crate::model::strip_context_window_suffix(spec);
    let bare = bare.trim().strip_prefix("combo/").unwrap_or(bare.trim());
    if bare.is_empty() || bare.contains('/') {
        None
    } else {
        Some(bare.to_string())
    }
}

/// Combo names the built-in router owns: a stored combo may not shadow
/// `auto` / `auto/*` (`isReservedComboName`, `autoComboNames` @v3.8.55).
pub fn is_reserved_combo_name(name: &str) -> bool {
    let bare = name.strip_prefix("combo/").unwrap_or(name).trim();
    bare == "auto"
        || bare.starts_with("auto/")
        || crate::router::combo::AUTO_COMBO_NAMES.contains(&bare)
}

/// Validate a combo before it is stored.
///
/// Mirrors `comboStepMetaSchema` in
/// `src/shared/validation/schemas/combo.ts@v3.8.55`: a step target is required,
/// weights are 0..100 (0 = "unset"), labels are short, and a combo owns at
/// least one member.
pub fn validate_combo(combo: &ManagedCombo) -> Result<(), String> {
    let name = combo.name.trim();
    if name.is_empty() {
        return Err("missing required field: name".to_string());
    }
    if name.chars().count() > 120 {
        return Err("combo name is longer than 120 characters".to_string());
    }
    if is_reserved_combo_name(name) {
        return Err(format!("'{name}' is reserved by the built-in auto router"));
    }
    // A combo named `provider/model` hijacks explicit provider requests
    // for that id; combo names are bare names (the `combo/` spelling is
    // how callers name one explicitly).
    if name.contains('/') {
        return Err(format!(
            "combo name '{name}' must not contain '/' (it would shadow a provider/model id)"
        ));
    }
    if name.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("combo name must not contain whitespace or control characters".to_string());
    }
    // Write-time strategy check: an unknown name used to be stored and then
    // silently ordered as `priority`. Reject it here (the upsert handler
    // turns this into a 400); combos already on disk keep booting through
    // the load-time warn + `priority` fallback.
    if let Some(strategy) = combo
        .strategy
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(error) = crate::router::combo::strategy_write_error(strategy) {
            return Err(error);
        }
    }
    if let Some(description) = &combo.description {
        crate::validate_stored_name(
            "combo description",
            description,
            MAX_COMBO_DESCRIPTION_CHARS,
        )?;
    }
    if combo.tags.len() > MAX_COMBO_TAGS {
        return Err(format!("a combo accepts at most {MAX_COMBO_TAGS} tags"));
    }
    for tag in &combo.tags {
        crate::validate_stored_name("combo tag", tag, 64)?;
    }
    combo.runtime_config().validate()?;
    if combo
        .default_model
        .as_deref()
        .is_some_and(|m| !m.trim().is_empty())
    {
        return Err(
            "default_model was removed: it never affected routing — order the steps instead"
                .to_string(),
        );
    }
    if combo.targets.is_empty() && combo.providers.is_empty() && combo.models.is_empty() {
        return Err("a combo needs at least one provider or model".to_string());
    }
    if combo.targets.len() > MAX_COMBO_TARGETS
        || combo.providers.len() > MAX_COMBO_TARGETS
        || combo.models.len() > MAX_COMBO_TARGETS
    {
        return Err(format!("a combo accepts at most {MAX_COMBO_TARGETS} steps"));
    }
    let effective_members = if !combo.targets.is_empty() {
        combo.targets.len()
    } else {
        combo.providers.len() + combo.models.len()
    };
    if effective_members > MAX_COMBO_TARGETS {
        return Err(format!("a combo accepts at most {MAX_COMBO_TARGETS} steps"));
    }
    for (field, entries) in [("provider", &combo.providers), ("model", &combo.models)] {
        for (index, entry) in entries.iter().enumerate() {
            let entry = entry.trim();
            if entry.is_empty() {
                return Err(format!("{field} {} is empty", index + 1));
            }
            if entry.chars().count() > 200 {
                return Err(format!(
                    "{field} {} is longer than 200 characters",
                    index + 1
                ));
            }
            if entry.chars().any(|c| c.is_control()) {
                return Err(format!(
                    "{field} {} must not contain control characters",
                    index + 1
                ));
            }
            if combo_member_ref(entry).as_deref() == Some(name) {
                return Err(format!("{field} {} references the combo itself", index + 1));
            }
        }
    }
    for (index, target) in combo.targets.iter().enumerate() {
        let step = index + 1;
        let spec = target.target.trim();
        if spec.is_empty() {
            return Err(format!("step {step} has no target"));
        }
        if spec.chars().count() > 200 {
            return Err(format!("step {step} target is longer than 200 characters"));
        }
        if !target.weight.is_finite() || !(0.0..=100.0).contains(&target.weight) {
            return Err(format!("step {step} weight must be between 0 and 100"));
        }
        // The `=weight` suffix in the spec string is validated too: `=inf`
        // or `=-5` used to store and then break weighted ordering.
        if let Some((_, suffix)) = spec.rsplit_once('=') {
            match suffix.parse::<f64>() {
                Ok(weight) if weight.is_finite() && (0.0..=100.0).contains(&weight) => {}
                // `=banana` stored silently as weight 1 before.
                _ => {
                    return Err(format!(
                        "step {step} weight suffix '={suffix}' must be a number between 0 and 100"
                    ))
                }
            }
        }
        if combo_member_ref(spec).as_deref() == Some(name) {
            return Err(format!("step {step} references the combo itself"));
        }
        if let Some(label) = &target.label {
            crate::validate_stored_name(&format!("step {step} label"), label, 120)?;
        }
        if let Some(schedule) = &target.schedule {
            schedule
                .validate()
                .map_err(|e| format!("step {step}: {e}"))?;
        }
        let check_connection_id = |field: &str, raw: &str| -> Result<(), String> {
            let id = raw.trim();
            if id.is_empty() {
                return Err(format!("step {step} {field} must not be empty"));
            }
            if id.chars().count() > 200 {
                return Err(format!("step {step} {field} is longer than 200 characters"));
            }
            if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(format!(
                    "step {step} {field} must not contain whitespace or control characters"
                ));
            }
            Ok(())
        };
        if let Some(pin) = &target.connection_id {
            check_connection_id("connection_id", pin)?;
        }
        if target.allowed_connection_ids.len() > MAX_ALLOWED_CONNECTION_IDS {
            return Err(format!(
                "step {step} allowed_connection_ids accepts at most {MAX_ALLOWED_CONNECTION_IDS} connections"
            ));
        }
        for id in &target.allowed_connection_ids {
            check_connection_id("allowed_connection_ids", id)?;
        }
        // Pin vs subset: one restriction spelling per step, explicitly.
        // Both set would leave the operator guessing whether the pin must
        // also be in the subset or overrides it.
        if target.connection_id.is_some() && !target.allowed_connection_ids.is_empty() {
            return Err(format!(
                "step {step} sets both connection_id (single-account pin) and allowed_connection_ids (account subset); keep only one"
            ));
        }
    }
    // Legacy `providers` specs carry the same `=weight` suffix and
    // get the same validation: `=-5`/`=inf` there stored silently
    // and weighted ordering fell back to uniform.
    let spec_weight = |spec: &str| -> Option<f64> {
        spec.rsplit_once('=')
            .and_then(|(_, suffix)| suffix.parse::<f64>().ok())
    };
    for (index, spec) in combo.providers.iter().enumerate() {
        if let Some((_, suffix)) = spec.trim().rsplit_once('=') {
            match suffix.parse::<f64>() {
                Ok(weight) if weight.is_finite() && (0.0..=100.0).contains(&weight) => {}
                _ => {
                    return Err(format!(
                        "provider {} weight suffix '={suffix}' must be a number between 0 and 100",
                        index + 1
                    ))
                }
            }
        }
    }
    // A weighted combo whose effective weights are all zero has no
    // declared distribution; silently serving uniform hides the
    // mistake. (Weight 0 on a step means unset and falls back to
    // the suffix, then to 1 when neither is present — only an
    // explicit all-zero spelling reaches here.)
    if combo.strategy.as_deref().map(str::trim) == Some("weighted") {
        let effective: Vec<f64> = if !combo.targets.is_empty() {
            combo
                .targets
                .iter()
                .filter(|t| t.enabled)
                .map(|t| {
                    if t.weight > 0.0 {
                        t.weight
                    } else {
                        spec_weight(t.target.trim()).unwrap_or(1.0)
                    }
                })
                .collect()
        } else if !combo.providers.is_empty() {
            combo
                .providers
                .iter()
                .map(|spec| spec_weight(spec.trim()).unwrap_or(1.0))
                .collect()
        } else {
            vec![1.0; combo.models.len()]
        };
        if !effective.is_empty() && effective.iter().all(|w| *w <= 0.0) {
            return Err("weighted combo needs at least one member with weight above 0".to_string());
        }
    }
    Ok(())
}

/// Write-time pin/subset check against the live connection store.
///
/// [`validate_combo`] is pure shape validation; this is the stateful half
/// the upsert handler runs before storing: a pin (and every subset
/// member) must name a connection
/// that exists, and when the step target is a leaf `provider/model` of a
/// registered provider, that connection must belong to the provider —
/// otherwise the step could never dispatch and the operator would only
/// learn that from skipped-candidate diagnostics at request time. A step
/// naming another combo or an `auto/*` router skips the provider check:
/// the pin applies to the expanded candidates and only candidates of the
/// pinned connection's provider can serve. Stored combos whose pinned
/// connection is later deleted keep loading; dispatch skips the step and
/// fails over to the next candidate.
pub fn validate_combo_pins(
    combo: &ManagedCombo,
    connection_provider: impl Fn(&str) -> Option<String>,
    is_registered_provider: impl Fn(&str) -> bool,
) -> Result<(), String> {
    for (index, target) in combo.targets.iter().enumerate() {
        let step = index + 1;
        // (field name for errors, connection id) for the pin and for
        // every subset member: both spellings get the same existence and
        // provider checks, so a subset cannot name a connection that
        // could never serve the step.
        let mut restricted: Vec<(&str, &str)> = Vec::new();
        if let Some(pin) = target
            .connection_id
            .as_deref()
            .map(str::trim)
            .filter(|pin| !pin.is_empty())
        {
            restricted.push(("connection_id", pin));
        }
        for id in &target.allowed_connection_ids {
            let id = id.trim();
            if !id.is_empty() {
                restricted.push(("allowed_connection_ids", id));
            }
        }
        if restricted.is_empty() {
            continue;
        }
        let spec = target.target.trim();
        let spec = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec);
        let target_provider = spec.split('/').next().unwrap_or(spec);
        for (field, id) in restricted {
            let Some(provider) = connection_provider(id) else {
                return Err(format!(
                    "step {step} {field} names unknown connection '{id}'"
                ));
            };
            if is_registered_provider(target_provider) && provider != target_provider {
                return Err(format!(
                    "step {step} {field} names connection '{id}' of provider '{provider}', but the step targets provider '{target_provider}'"
                ));
            }
        }
    }
    Ok(())
}

/// Extra same-candidate attempts one combo may make after a retryable
/// failure (429 / 408 / 5xx). Bounded so a combo cannot turn one client
/// request into an unbounded upstream fan-out; the per-request attempt
/// budget (`MAX_GLOBAL_ATTEMPTS`) still applies on top.
pub const MAX_COMBO_RETRIES: u32 = 5;
/// Longest pause between two attempts of the same candidate.
pub const MAX_COMBO_RETRY_DELAY_MS: u64 = 30_000;
/// Operator note shown on the combo row; display only, never routed on.
pub const MAX_COMBO_DESCRIPTION_CHARS: usize = 500;

/// Runtime behaviour of one combo, as the dispatch loop honours it.
///
/// Semantics (the outermost combo named by the request owns these; a
/// nested combo's own values do not apply while it is a step):
/// * `max_retries` — after a candidate fails with a retryable status
///   (429, 408, or 5xx), dispatch that same candidate again, up to this
///   many extra times, before failing over to the next candidate. The
///   retry bypasses the cooldown the failure just recorded (the operator
///   asked for the same candidate again) but not model bans or the quota
///   gate. Client errors (other 4xx) are never retried: the next
///   candidate gets its chance instead.
/// * `retry_delay_ms` — pause before each such retry.
/// * `failover_on_429` — when `false`, a 429 that survives the retries
///   above ends the chain and is returned to the caller instead of
///   trying the next candidate. Sibling-account rotation inside the
///   candidate still happens first; this only governs moving on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComboRuntimeConfig {
    #[serde(default)]
    pub max_retries: u32,
    #[serde(default)]
    pub retry_delay_ms: u64,
    #[serde(default = "yes")]
    pub failover_on_429: bool,
}

impl Default for ComboRuntimeConfig {
    fn default() -> Self {
        Self {
            max_retries: 0,
            retry_delay_ms: 0,
            failover_on_429: true,
        }
    }
}

impl ComboRuntimeConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.max_retries > MAX_COMBO_RETRIES {
            return Err(format!(
                "max_retries must be between 0 and {MAX_COMBO_RETRIES}"
            ));
        }
        if self.retry_delay_ms > MAX_COMBO_RETRY_DELAY_MS {
            return Err(format!(
                "retry_delay_ms must be between 0 and {MAX_COMBO_RETRY_DELAY_MS}"
            ));
        }
        Ok(())
    }

    /// Statuses worth another attempt on the same candidate: rate limit,
    /// request timeout, and server/transport failures. Other 4xx answer
    /// the request shape, so repeating them only burns quota.
    pub fn is_retryable_status(status: u16) -> bool {
        status == 429 || status == 408 || status >= 500
    }

    /// May this candidate be dispatched again after `retries_done`
    /// retries already ran for it in this request?
    pub fn should_retry(&self, status: u16, retries_done: u32) -> bool {
        Self::is_retryable_status(status) && retries_done < self.max_retries
    }

    /// Does this failure end the chain instead of failing over?
    pub fn stops_chain(&self, status: u16) -> bool {
        status == 429 && !self.failover_on_429
    }
}

/// Keys a combo write may carry. Anything else is rejected at the API
/// boundary instead of being silently dropped: an operator who sends
/// `concurrency` or a per-step `timeout_ms` must learn the gateway does
/// not honour it, not discover it from behaviour. (The stored file keeps
/// the lenient parser, so an old/hand-edited combos.json still boots.)
pub fn unknown_combo_fields(value: &serde_json::Value) -> Vec<String> {
    const COMBO_KEYS: &[&str] = &[
        "id",
        "name",
        "description",
        "strategy",
        "providers",
        "models",
        "targets",
        "enabled",
        "tags",
        "created_at_ms",
        "max_retries",
        "maxRetries",
        "retries",
        "retry_delay_ms",
        "retryDelayMs",
        "failover_on_429",
        "failoverOn429",
    ];
    const TARGET_KEYS: &[&str] = &[
        "target",
        "weight",
        "label",
        "hidden",
        "fallback_only_on_quota_exhaustion",
        "schedule",
        "enabled",
        "connection_id",
        "connectionId",
        "account_id",
        "accountId",
        "allowed_connection_ids",
        "allowedConnectionIds",
        "allowed_account_ids",
        "allowedAccountIds",
    ];
    let mut unknown = Vec::new();
    let Some(obj) = value.as_object() else {
        return unknown;
    };
    for key in obj.keys() {
        if !COMBO_KEYS.contains(&key.as_str()) {
            unknown.push(key.clone());
        }
    }
    if let Some(targets) = obj.get("targets").and_then(|t| t.as_array()) {
        for (index, target) in targets.iter().enumerate() {
            if let Some(step) = target.as_object() {
                for key in step.keys() {
                    if !TARGET_KEYS.contains(&key.as_str()) {
                        unknown.push(format!("targets[{}].{key}", index));
                    }
                }
            }
        }
    }
    if let Some(targets) = obj.get("targets").and_then(|t| t.as_array()) {
        for (index, target) in targets.iter().enumerate() {
            if let Some(schedule) = target.get("schedule").and_then(|v| v.as_object()) {
                for key in schedule.keys() {
                    if !matches!(key.as_str(), "timezone" | "mode" | "windows") {
                        unknown.push(format!("targets[{index}].schedule.{key}"));
                    }
                }
                if let Some(windows) = schedule.get("windows").and_then(|v| v.as_array()) {
                    for (w, window) in windows.iter().enumerate() {
                        if let Some(window) = window.as_object() {
                            for key in window.keys() {
                                if !matches!(key.as_str(), "days" | "start" | "end") {
                                    unknown.push(format!(
                                        "targets[{index}].schedule.windows[{w}].{key}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    unknown
}

/// Rewrite advertised camelCase aliases to canonical snake_case keys
/// in place. Merging a PATCH carrying `maxRetries` onto a stored
/// combo carrying `max_retries` otherwise produced a duplicate-field
/// serde error on every such patch. Both spellings with different
/// values is a caller conflict, never silent last-wins.
pub fn canonicalize_combo_aliases(value: &mut serde_json::Value) -> Result<(), String> {
    const ALIASES: &[(&str, &str)] = &[
        ("maxRetries", "max_retries"),
        ("retries", "max_retries"),
        ("retryDelayMs", "retry_delay_ms"),
        ("failoverOn429", "failover_on_429"),
    ];
    const TARGET_ALIASES: &[(&str, &str)] = &[
        ("connectionId", "connection_id"),
        ("accountId", "account_id"),
        ("allowedConnectionIds", "allowed_connection_ids"),
        ("allowedAccountIds", "allowed_account_ids"),
        (
            "fallbackOnlyOnQuotaExhaustion",
            "fallback_only_on_quota_exhaustion",
        ),
    ];
    fn rewrite(
        object: &mut serde_json::Map<String, serde_json::Value>,
        aliases: &[(&str, &str)],
    ) -> Result<(), String> {
        for (alias, canonical) in aliases {
            if let Some(value) = object.remove(*alias) {
                match object.get(*canonical) {
                    Some(existing) if *existing != value => {
                        return Err(format!(
                            "combo field '{canonical}' given twice with different values ('{alias}' and '{canonical}'); send one spelling"
                        ));
                    }
                    Some(_) => {}
                    None => {
                        object.insert(canonical.to_string(), value);
                    }
                }
            }
        }
        Ok(())
    }
    if let Some(object) = value.as_object_mut() {
        rewrite(object, ALIASES)?;
        if let Some(targets) = object.get_mut("targets").and_then(|t| t.as_array_mut()) {
            for target in targets {
                if let Some(step) = target.as_object_mut() {
                    rewrite(step, TARGET_ALIASES)?;
                }
            }
        }
    }
    Ok(())
}

/// One dashboard-managed combo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedCombo {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Operator note shown on the combo row (display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// priority | round-robin | weighted | random | least-used | p2c |
    /// cost-optimized | context-optimized | lkgp | smart (legacy
    /// spellings in stored rows migrate at routing time)
    #[serde(default)]
    pub strategy: Option<String>,
    /// `provider` or `provider/model` entries, in failover order
    #[serde(default)]
    pub providers: Vec<String>,
    #[serde(default)]
    pub models: Vec<String>,
    /// Structured members carrying per-target metadata (v3.8.55 step objects).
    /// When non-empty this is the authoritative member order; `providers` and
    /// `models` remain populated for `omniroute.toml` and older clients.
    #[serde(default)]
    pub targets: Vec<ComboTarget>,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Removed: this was stored and echoed but never read by routing or
    /// response shaping, so it promised behaviour that did not exist
    /// (flagged in Eli's PR #41). The field stays deserializable only so a
    /// legacy `combos.json` still loads; it is never serialized again and
    /// [`validate_combo`] rejects a non-empty value on write instead of
    /// silently storing another inert promise.
    #[serde(default, skip_serializing)]
    pub default_model: Option<String>,
    /// context-handoff / thinking badges shown on the row
    #[serde(default)]
    pub tags: Vec<String>,
    /// Extra same-candidate attempts after a retryable failure; see
    /// [`ComboRuntimeConfig`].
    #[serde(default, alias = "maxRetries", alias = "retries")]
    pub max_retries: u32,
    /// Pause before each same-candidate retry, milliseconds.
    #[serde(default, alias = "retryDelayMs")]
    pub retry_delay_ms: u64,
    /// `false` returns a surviving 429 to the caller instead of trying
    /// the next candidate.
    #[serde(default = "yes", alias = "failoverOn429")]
    pub failover_on_429: bool,
    #[serde(default)]
    pub created_at_ms: u128,
}

impl Default for ManagedCombo {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: None,
            strategy: None,
            providers: Vec::new(),
            models: Vec::new(),
            targets: Vec::new(),
            enabled: true,
            default_model: None,
            tags: Vec::new(),
            max_retries: 0,
            retry_delay_ms: 0,
            failover_on_429: true,
            created_at_ms: 0,
        }
    }
}

fn yes() -> bool {
    true
}

impl ManagedCombo {
    /// Member specs in failover order: structured `targets` when present,
    /// otherwise the legacy `providers` + `models` strings.
    pub fn member_specs(&self) -> Vec<String> {
        if !self.targets.is_empty() {
            return self
                .targets
                .iter()
                .filter(|t| t.enabled && !t.target.is_empty())
                .take(MAX_COMBO_TARGETS)
                .map(|t| t.target.clone())
                .collect();
        }
        self.providers
            .iter()
            .chain(self.models.iter())
            .take(MAX_COMBO_TARGETS)
            .cloned()
            .collect()
    }

    /// Trim the operator's input and keep the legacy `providers` mirror in
    /// step order, so config readers and older clients still see the chain.
    fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        if let Some(description) = self.description.as_mut() {
            *description = description.trim().to_string();
        }
        if self.description.as_deref() == Some("") {
            self.description = None;
        }
        // Legacy rows may still carry the removed inert field; any rewrite
        // drops it for good (it is also `skip_serializing`).
        self.default_model = None;
        for target in &mut self.targets {
            target.target = target.target.trim().to_string();
            if let Some(label) = target.label.as_mut() {
                *label = label.trim().to_string();
            }
            if target.label.as_deref() == Some("") {
                target.label = None;
            }
            if let Some(pin) = target.connection_id.as_mut() {
                *pin = pin.trim().to_string();
            }
            if target.connection_id.as_deref() == Some("") {
                target.connection_id = None;
            }
            let mut seen = std::collections::HashSet::new();
            let mut kept: Vec<String> = Vec::new();
            for id in target.allowed_connection_ids.drain(..) {
                let id = id.trim().to_string();
                if !id.is_empty() && seen.insert(id.clone()) {
                    kept.push(id);
                }
            }
            target.allowed_connection_ids = kept;
            if let Some(schedule) = target.schedule.as_mut() {
                schedule.normalize();
            }
        }
        self.targets.retain(|t| !t.target.is_empty());
        // Tags are display chips: trim, drop blanks, dedupe in order so
        // the editor's comma-split and a raw API write store the same list.
        let mut seen = std::collections::HashSet::new();
        let mut tags: Vec<String> = Vec::new();
        for tag in self.tags.drain(..) {
            let tag = tag.trim().to_string();
            if !tag.is_empty() && seen.insert(tag.clone()) {
                tags.push(tag);
            }
        }
        self.tags = tags;
        if !self.targets.is_empty() {
            self.providers = self.member_specs();
        }
    }

    /// Metadata attached to one member, matched on its spec string.
    pub fn target_for(&self, spec: &str) -> Option<&ComboTarget> {
        self.targets.iter().find(|t| t.target == spec)
    }

    /// The runtime behaviour the dispatch loop honours for this combo.
    pub fn runtime_config(&self) -> ComboRuntimeConfig {
        ComboRuntimeConfig {
            max_retries: self.max_retries,
            retry_delay_ms: self.retry_delay_ms,
            failover_on_429: self.failover_on_429,
        }
    }

    /// Deterministic strategies keep a fixed order; the rest are smart routers.
    pub fn is_deterministic(&self) -> bool {
        crate::router::combo::is_deterministic_strategy(
            self.strategy.as_deref().unwrap_or("priority"),
        )
    }
}

/// Why a combo upsert was refused. The distinction is the HTTP
/// status: a duplicate name is the caller's conflict (409), a persist
/// failure is the gateway's fault (500). Lumping both into one string
/// made every duplicate-name save a 500.
#[derive(Debug)]
pub enum ComboUpsertError {
    DuplicateName(String),
    Invalid(String),
    Persist(String),
}

impl std::fmt::Display for ComboUpsertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DuplicateName(message) | Self::Invalid(message) | Self::Persist(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for ComboUpsertError {}

impl From<String> for ComboUpsertError {
    fn from(message: String) -> Self {
        Self::Persist(message)
    }
}

fn combo_cycle_through(list: &[ManagedCombo], candidate: &ManagedCombo) -> bool {
    fn reaches(
        name: &str,
        target: &str,
        list: &[ManagedCombo],
        candidate: &ManagedCombo,
        seen: &mut std::collections::HashSet<String>,
    ) -> bool {
        if name == target {
            return true;
        }
        if !seen.insert(name.to_string()) {
            return false;
        }
        let combo = if candidate.name.trim() == name {
            Some(candidate)
        } else {
            list.iter()
                .find(|c| c.name.trim() == name && c.id != candidate.id)
        };
        let Some(combo) = combo else { return false };
        combo
            .member_specs()
            .iter()
            .filter_map(|spec| combo_member_ref(spec))
            .any(|member| reaches(&member, target, list, candidate, seen))
    }
    let target = candidate.name.trim();
    candidate
        .member_specs()
        .iter()
        .filter_map(|spec| combo_member_ref(spec))
        .any(|member| {
            reaches(
                &member,
                target,
                list,
                candidate,
                &mut std::collections::HashSet::new(),
            )
        })
}

pub struct ComboStore {
    combos: RwLock<Vec<ManagedCombo>>,
    path: PathBuf,
    health: crate::StoreHealth,
    /// Bumped on every mutation (in `persist`): dashboard caches
    /// key on it so combo edits show immediately, not after TTL.
    generation: std::sync::atomic::AtomicU64,
}

impl ComboStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("combos.json");
        let mut seen_ids = std::collections::HashSet::new();
        let (combos, load_error, write_blocked) =
            crate::load_json_array_salvage::<ManagedCombo, _>(&path, |combo| {
                !combo.name.trim().is_empty()
                    && (combo.id.is_empty() || seen_ids.insert(combo.id.clone()))
            });
        // Stored combos predate write-time strategy validation (or were
        // hand-edited): warn and keep booting — ordering falls back to
        // `priority` for the unknown name, the stored value stays visible
        // so the operator can fix it in the dashboard.
        for combo in &combos {
            if let Some(strategy) = combo
                .strategy
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !crate::router::combo::is_known_strategy(strategy) {
                    tracing::warn!(
                        combo = %combo.name,
                        strategy,
                        "stored combo has an unknown strategy; ordering falls back to priority until it is fixed"
                    );
                }
            }
        }
        Self {
            combos: RwLock::new(combos),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
            generation: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn reload(&self) {
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => {
                match serde_json::from_str::<Vec<ManagedCombo>>(&text) {
                    Ok(mut combos) => {
                    // Same dedupe as load: duplicate ids/names from a
                    // restore must not resurrect shadow records.
                    let mut seen_ids = std::collections::HashSet::new();
                    let mut seen_names = std::collections::HashSet::new();
                    combos.retain(|c| {
                        !c.name.trim().is_empty()
                            && (c.id.is_empty() || seen_ids.insert(c.id.clone()))
                            && seen_names.insert(c.name.trim().to_string())
                    });
                    *self.combos.write().unwrap_or_else(|e| e.into_inner()) = combos;
                    self.generation
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    self.health.clear_after_reload();
                    }
                    Err(e) => self.health.block_after_reload(format!(
                        "combos.json is corrupt ({e}); writes blocked"
                    )),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.combos.write().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                self.generation
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "combos.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    fn persist(&self, list: &[ManagedCombo]) -> Result<(), String> {
        // Unknown/future combo fields on disk would be dropped by
        // this rewrite; refuse instead (GAP6 G2). `default_model`
        // is the one exception: a known removed legacy field that
        // normalize() drops on purpose, so its presence must not
        // brick every edit of a legacy combos.json.
        if let Ok(text) = crate::read_regular_file_to_string(&self.path) {
            if let Ok(serde_json::Value::Array(rows)) =
                serde_json::from_str::<serde_json::Value>(&text)
            {
                let mut unknown: Vec<String> = rows
                    .iter()
                    .flat_map(unknown_combo_fields)
                    .filter(|field| field != "default_model")
                    .collect();
                unknown.sort();
                unknown.dedup();
                unknown.truncate(16);
                if !unknown.is_empty() {
                    return Err(crate::unknown_fields_persist_error(
                        "combos.json",
                        &unknown,
                    ));
                }
            }
        }
        self.health
            .check_persist("combo store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Atomic replace (unique tmp + fsync + rename), never a truncating
        // `fs::write`: a crash mid-write used to leave combos.json torn,
        // and the loader's parse-or-default then silently dropped every
        // managed combo on the next boot.
        let text = serde_json::to_string_pretty(list)
            .map_err(|e| format!("failed to serialize combos: {e}"))?;
        crate::write_secret_file(&self.path, &text)
            .map_err(|e| format!("failed to persist combos to {}: {e}", self.path.display()))
    }

    /// Apply one mutation under the write lock and persist before
    /// reporting success. The old clone-persist-swap shape lost concurrent
    /// updates (last swap wins) and ignored write errors, so the dashboard
    /// confirmed saves a restart would undo. A persist error rolls the
    /// in-memory list back and surfaces to the caller.
    fn mutate<T>(
        &self,
        apply: impl FnOnce(&mut Vec<ManagedCombo>) -> Option<T>,
    ) -> Result<Option<T>, String> {
        self.mutate_checked(|list| Ok(apply(list)))
    }

    /// [`Self::mutate`] with a validation error channel: the check runs
    /// under the same write lock as the mutation (no check-then-act race),
    /// and a rejected mutation neither persists nor bumps the generation.
    fn mutate_checked<T, E: From<String>>(
        &self,
        apply: impl FnOnce(&mut Vec<ManagedCombo>) -> Result<Option<T>, E>,
    ) -> Result<Option<T>, E> {
        let mut list = self.combos.write().unwrap_or_else(|e| e.into_inner());
        let backup = list.clone();
        let Some(out) = apply(&mut list)? else {
            return Ok(None);
        };
        if let Err(e) = self.persist(&list) {
            *list = backup;
            return Err(E::from(e));
        }
        Ok(Some(out))
    }

    pub fn list(&self) -> Vec<ManagedCombo> {
        self.combos
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn get(&self, id: &str) -> Option<ManagedCombo> {
        self.list().into_iter().find(|c| c.id == id || c.name == id)
    }

    /// Best-effort wrapper for tests/internal seeding; handlers use
    /// [`Self::try_upsert`] so a persist failure is a 500, not a combo
    /// that vanishes on restart.
    pub fn upsert(&self, combo: ManagedCombo) -> ManagedCombo {
        self.try_upsert(combo)
            .unwrap_or_else(|e| panic!("combo upsert failed to persist: {e}"))
    }

    /// Test-only seeding of legacy stored combos that write-time
    /// validation now rejects (e.g. cycles): routing must still
    /// terminate on them, so fixtures need a way to store them.
    #[cfg(test)]
    pub fn seed_unchecked_for_tests(&self, mut combo: ManagedCombo) {
        combo.normalize();
        if combo.id.is_empty() {
            combo.id = format!("combo_{}", crate::server::security::random_id(8));
        }
        if combo.created_at_ms == 0 {
            combo.created_at_ms = crate::server::security::now_ms();
        }
        self.mutate(|list| {
            if let Some(slot) = list.iter_mut().find(|c| c.id == combo.id) {
                *slot = combo;
            } else {
                list.push(combo);
            }
            Some(())
        })
        .expect("seed unchecked combo");
    }

    pub fn try_upsert(&self, mut combo: ManagedCombo) -> Result<ManagedCombo, ComboUpsertError> {
        combo.normalize();
        // Internal gate: every writer (handlers, onboarding, sqlite
        // import, future callers) goes through validate_combo here,
        // so a >1024-step or otherwise invalid combo cannot enter
        // by bypassing a handler's own check.
        validate_combo(&combo).map_err(ComboUpsertError::Invalid)?;
        if combo.id.is_empty() {
            combo.id = format!("combo_{}", crate::server::security::random_id(8));
        }
        if combo.created_at_ms == 0 {
            combo.created_at_ms = crate::server::security::now_ms();
        }
        let saved = self
            .mutate_checked(|list| {
                // Names are the routing key: a second combo with the same
                // name makes every name lookup (dispatch, toggle, delete)
                // ambiguous, so reject it instead of storing a shadow.
                // Updating the same combo (same id) under its own name, or
                // renaming onto a free name, stays allowed.
                if list
                    .iter()
                    .any(|c| c.id != combo.id && c.name.trim() == combo.name)
                {
                    return Err(ComboUpsertError::DuplicateName(format!(
                        "a combo named '{}' already exists",
                        combo.name
                    )));
                }
                if !list.iter().any(|c| c.id == combo.id) && list.len() >= MAX_MANAGED_COMBOS {
                    return Err(ComboUpsertError::Invalid(format!(
                        "at most {MAX_MANAGED_COMBOS} managed combos are stored"
                    )));
                }
                if combo_cycle_through(list, &combo) {
                    return Err(ComboUpsertError::Invalid(format!(
                        "combo '{}' would reference itself through a cycle",
                        combo.name
                    )));
                }
                match list.iter_mut().find(|c| c.id == combo.id) {
                    Some(slot) => *slot = combo.clone(),
                    None => list.push(combo.clone()),
                }
                Ok(Some(combo))
            })?
            .expect("upsert always applies");
        Ok(saved)
    }

    /// An update that omits `tags` entirely keeps the stored tags; only an
    /// explicit list (including `[]`, the editor's cleared field) replaces
    /// them. Without this, any client that round-trips a combo shape
    /// without the field silently wipes the operator's tags on save.
    pub fn preserve_omitted_tags(&self, combo: &mut ManagedCombo, tags_present: bool) {
        if tags_present || combo.id.is_empty() {
            return;
        }
        if let Some(existing) = self.get(&combo.id) {
            combo.tags = existing.tags;
        }
    }

    /// Conditional restore for onboarding rollback: replace the
    /// slot (exact id) only while it still equals `installed`
    /// (serde equality; `default_model` is skip-serializing and
    /// ignored). `restore: None` removes it. Returns Ok(true) when
    /// restored/removed, Ok(false) when skipped because a
    /// concurrent edit/delete/recreate won — never resurrects or
    /// clobbers that edit. Atomic under the store write lock.
    pub fn restore_if_unchanged(
        &self,
        installed: &ManagedCombo,
        restore: Option<ManagedCombo>,
    ) -> Result<bool, String> {
        let same = |a: &ManagedCombo, b: &ManagedCombo| {
            serde_json::to_value(a).ok() == serde_json::to_value(b).ok()
        };
        Ok(self
            .mutate(|list| {
                let position = list.iter().position(|c| c.id == installed.id)?;
                if !same(&list[position], installed) {
                    return None;
                }
                match restore {
                    Some(prior) => list[position] = prior,
                    None => {
                        list.remove(position);
                    }
                }
                Some(())
            })?
            .is_some())
    }

    pub fn remove(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .mutate(|list| {
                // Exactly one combo goes: an exact id match wins over a
                // name match, and legacy duplicate names on disk lose one
                // entry per delete instead of all of them at once.
                let position = list
                    .iter()
                    .position(|c| c.id == id)
                    .or_else(|| list.iter().position(|c| c.name == id))?;
                list.remove(position);
                Some(())
            })?
            .is_some())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool, String> {
        Ok(self
            .mutate(|list| {
                let position = list
                    .iter()
                    .position(|x| x.id == id)
                    .or_else(|| list.iter().position(|x| x.name == id))?;
                list[position].enabled = enabled;
                Some(())
            })?
            .is_some())
    }
}

/// Per-provider quota override shown on the quota page.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct QuotaOverride {
    pub provider: String,
    #[serde(default)]
    pub label: Option<String>,
    /// account tier shown as a chip: 未知 | 免费 | 付费
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub auth_kind: Option<String>,
    #[serde(default)]
    pub balance: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
    /// Per-account requests-per-minute ceiling: derives severity AND
    /// gates admission (folded into the quota tracker's rpm limiter)
    #[serde(default)]
    pub cutoff: Option<f64>,
    #[serde(default)]
    pub rpm: Option<u64>,
    #[serde(default)]
    pub concurrent: Option<u64>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub updated_at_ms: u128,
}

impl QuotaOverride {
    /// Owner rules for one stored row, shared by the write path
    /// (`try_upsert`) and backup restore validation: a row the
    /// owner would reject on save, or salvage-drop at boot (empty
    /// provider), must not enter through a restore either.
    pub fn validate(&self) -> Result<(), String> {
        if self.provider.trim().is_empty() {
            return Err("provider must not be empty".to_string());
        }
        for (field, value, max) in [
            ("label", &self.label, 200usize),
            ("tier", &self.tier, 64),
            ("auth_kind", &self.auth_kind, 64),
            ("currency", &self.currency, 16),
            ("note", &self.note, 500),
        ] {
            if let Some(value) = value {
                crate::validate_stored_name(field, value, max)?;
            }
        }
        if self
            .cutoff
            .is_some_and(|c| !c.is_finite() || c < 0.0 || c > 100_000.0)
        {
            return Err("cutoff must be between 0 and 100000".to_string());
        }
        if self.rpm.is_some_and(|v| v > 100_000) {
            return Err("rpm must be at most 100000".to_string());
        }
        if self.concurrent.is_some_and(|v| v > 10_000) {
            return Err("concurrent must be at most 10000".to_string());
        }
        if self.balance.is_some_and(|b| !b.is_finite()) {
            return Err("balance must be a finite number".to_string());
        }
        Ok(())
    }
}

pub struct QuotaStore {
    overrides: RwLock<Vec<QuotaOverride>>,
    path: PathBuf,
    health: crate::StoreHealth,
}

impl QuotaStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("quotas.json");
        let mut seen = std::collections::HashSet::new();
        let (overrides, load_error, write_blocked) =
            crate::load_json_array_salvage::<QuotaOverride, _>(&path, |row| {
                row.validate().is_ok() && seen.insert(row.provider.clone())
            });
        Self {
            overrides: RwLock::new(overrides),
            path,
            health: crate::StoreHealth::new(load_error, write_blocked),
        }
    }

    pub fn reload(&self) {
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => {
                match serde_json::from_str::<Vec<QuotaOverride>>(&text) {
                    Ok(value) => {
                    // Same salvage predicate as boot: owner-invalid
                    // and duplicate-provider rows are dropped, never
                    // installed raw by a restore reload.
                    let mut seen = std::collections::HashSet::new();
                    let value: Vec<QuotaOverride> = value
                        .into_iter()
                        .filter(|row| {
                            row.validate().is_ok() && seen.insert(row.provider.clone())
                        })
                        .collect();
                    *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = value;
                    self.health.clear_after_reload();
                    }
                    Err(e) => self.health.block_after_reload(format!(
                        "quotas.json is corrupt ({e}); writes blocked"
                    )),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.overrides.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "quotas.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    fn persist(&self, list: &[QuotaOverride]) -> Result<(), String> {
        self.health
            .check_persist("quota store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        // Unknown/future quota fields on disk would be dropped by
        // this typed rewrite; refuse instead, like the sibling
        // stores (GAP6 G2). Boot salvage rewrite still only runs
        // after byte-for-byte quarantine.
        const KNOWN: &[&str] = &[
            "provider",
            "label",
            "tier",
            "auth_kind",
            "balance",
            "currency",
            "cutoff",
            "rpm",
            "concurrent",
            "note",
            "updated_at_ms",
        ];
        let unknown = crate::unknown_array_record_fields(&self.path, KNOWN, None);
        if !unknown.is_empty() {
            return Err(crate::unknown_fields_persist_error(
                "quotas.json",
                &unknown,
            ));
        }
        // Atomic replace, same reasoning as ComboStore::persist: a torn
        // quotas.json parses as "no overrides" on the next boot.
        let text = serde_json::to_string_pretty(list)
            .map_err(|e| format!("failed to serialize quota overrides: {e}"))?;
        crate::write_secret_file(&self.path, &text).map_err(|e| {
            format!(
                "failed to persist quota overrides to {}: {e}",
                self.path.display()
            )
        })
    }

    pub fn list(&self) -> Vec<QuotaOverride> {
        self.overrides
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Operator cutoffs as per-account rpm caps for the quota tracker:
    /// provider -> cap. A stored cutoff is window hits per minute;
    /// non-positive means no cutoff, fractional floors (min 1).
    pub fn cutoffs(&self) -> std::collections::HashMap<String, u64> {
        self.list()
            .into_iter()
            .filter_map(|o| {
                let cap = o.cutoff.filter(|c| c.is_finite() && *c > 0.0)?;
                Some((o.provider, (cap.floor() as u64).max(1)))
            })
            .collect()
    }

    pub fn try_upsert(&self, mut o: QuotaOverride) -> Result<QuotaOverride, String> {
        o.validate()?;
        o.updated_at_ms = crate::server::security::now_ms();
        // Mutate under the write lock and persist before success; a write
        // error rolls back instead of confirming a save restart would undo.
        let mut list = self.overrides.write().unwrap_or_else(|e| e.into_inner());
        let backup = list.clone();
        match list.iter_mut().find(|x| x.provider == o.provider) {
            Some(slot) => *slot = o.clone(),
            None => list.push(o.clone()),
        }
        if let Err(e) = self.persist(&list) {
            *list = backup;
            return Err(e);
        }
        Ok(o)
    }

    /// Severity from the live window usage vs the configured cutoff.
    pub fn severity(window_hits: u64, cutoff: Option<f64>) -> &'static str {
        match cutoff {
            Some(c) if c > 0.0 => {
                let ratio = window_hits as f64 / c;
                if ratio >= 0.9 {
                    "critical"
                } else if ratio >= 0.7 {
                    "warning"
                } else {
                    "healthy"
                }
            }
            _ => "unknown",
        }
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;

    fn step(target: &str) -> ComboTarget {
        ComboTarget {
            target: target.to_string(),
            enabled: true,
            ..Default::default()
        }
    }

    fn combo(name: &str, targets: Vec<ComboTarget>) -> ManagedCombo {
        ManagedCombo {
            id: String::new(),
            name: name.to_string(),
            strategy: Some("priority".to_string()),
            providers: Vec::new(),
            models: Vec::new(),
            targets,
            enabled: true,
            default_model: None,
            tags: Vec::new(),
            created_at_ms: 0,
            ..Default::default()
        }
    }

    #[test]
    fn block5_quota_reload_drops_empty_and_duplicate_providers() {
        // Reload installs the boot salvage predicate, never raw
        // rows: empty/duplicate providers are dropped.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("quotas.json"),
            r#"[{"provider":"acme","cutoff":5},{"provider":""},{"provider":"acme","cutoff":9},{"provider":"beta"}]"#,
        )
        .unwrap();
        let store = QuotaStore::new(dir.path());
        store.reload();
        let providers: Vec<String> =
            store.list().into_iter().map(|row| row.provider).collect();
        assert_eq!(providers, vec!["acme".to_string(), "beta".to_string()]);
        // Owner validation shared with backup restore.
        assert!(QuotaOverride {
            provider: "acme".into(),
            cutoff: Some(-1.0),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(QuotaOverride {
            provider: "acme".into(),
            cutoff: Some(5.0),
            ..Default::default()
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn block6_quota_override_reload_and_boot_validate_rows() {
        // Reload/boot must apply owner validation, not only
        // empty/duplicate salvage: invalid cutoff/rpm/concurrent/
        // balance/label rows never install.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("quotas.json"),
            r#"[{"provider":"good","cutoff":5},{"provider":"neg","cutoff":-1},{"provider":"huge","cutoff":100001},{"provider":"rpm","rpm":100001},{"provider":"conc","concurrent":10001}]"#,
        )
        .unwrap();
        let store = QuotaStore::new(dir.path());
        let providers: Vec<String> =
            store.list().into_iter().map(|row| row.provider).collect();
        assert_eq!(providers, vec!["good".to_string()], "boot validates");
        std::fs::write(
            dir.path().join("quotas.json"),
            r#"[{"provider":"good2","cutoff":5},{"provider":"neg2","cutoff":-2}]"#,
        )
        .unwrap();
        store.reload();
        let providers: Vec<String> =
            store.list().into_iter().map(|row| row.provider).collect();
        assert_eq!(providers, vec!["good2".to_string()], "reload validates");
    }

    #[test]
    fn quota_persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields in a stored row: a mutation must
        // refuse and leave the file byte-identical (and memory
        // unchanged), like the sibling stores, not silently drop
        // them in a typed rewrite.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("quotas.json");
        let stored = r#"[{"provider":"acme","cutoff":5,"future_quota_field":1},{"provider":"beta","future_quota_field":2,"another_future_field":3}]"#;
        std::fs::write(&path, stored).unwrap();
        let store = QuotaStore::new(dir.path());
        assert_eq!(store.list().len(), 2);
        let err = store
            .try_upsert(QuotaOverride {
                provider: "acme".into(),
                cutoff: Some(9.0),
                ..Default::default()
            })
            .unwrap_err();
        for label in ["future_quota_field", "another_future_field"] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        let acme = store
            .list()
            .into_iter()
            .find(|row| row.provider == "acme")
            .unwrap();
        assert_eq!(acme.cutoff, Some(5.0), "memory rolled back");
    }

    #[test]
    fn the_builtin_auto_names_are_reserved() {
        for name in ["auto", "auto/free", "auto/best-free", "combo/auto/free"] {
            assert!(is_reserved_combo_name(name), "{name} must be reserved");
            let err = validate_combo(&combo(name, vec![step("alpha/m")]))
                .expect_err("a reserved name must be rejected");
            assert!(err.contains("reserved"), "{err}");
        }
        assert!(!is_reserved_combo_name("coding-free"));
    }

    #[test]
    fn a_step_list_is_validated_before_it_is_stored() {
        assert!(
            validate_combo(&combo("coding", Vec::new())).is_err(),
            "a combo needs a member"
        );
        assert!(validate_combo(&combo("coding", vec![step("  ")])).is_err());
        let heavy = ComboTarget {
            weight: 101.0,
            ..step("alpha/m")
        };
        assert!(validate_combo(&combo("coding", vec![heavy])).is_err());
        let long_label = ComboTarget {
            label: Some("x".repeat(121)),
            ..step("alpha/m")
        };
        assert!(validate_combo(&combo("coding", vec![long_label])).is_err());
        let mut too_many = Vec::new();
        for _ in 0..MAX_COMBO_TARGETS + 1 {
            too_many.push(step("alpha/m"));
        }
        assert!(validate_combo(&combo("coding", too_many)).is_err());
        assert!(validate_combo(&combo("coding", vec![step("alpha/m")])).is_ok());
        // Imported aggregator combos carry hundreds of model steps; the
        // old 64 cap skipped them on sqlite import.
        let imported: Vec<ComboTarget> =
            (0..500).map(|i| step(&format!("agg/model-{i}"))).collect();
        assert!(validate_combo(&combo("groupdemo", imported)).is_ok());
    }

    #[test]
    fn weighted_weights_are_validated_on_every_spelling() {
        // Providers-list suffixes: negative/inf refused, not uniform.
        for spec in ["alpha/m=-5", "alpha/m=inf"] {
            let mut c = combo("coding", Vec::new());
            c.providers = vec![spec.into(), "beta/m=1".into()];
            c.strategy = Some("weighted".into());
            assert!(validate_combo(&c).is_err(), "{spec}");
        }
        // All-zero weighted: no distribution declared.
        let mut c = combo("coding", Vec::new());
        c.providers = vec!["alpha/m=0".into(), "beta/m=0".into()];
        c.strategy = Some("weighted".into());
        let err = validate_combo(&c).unwrap_err();
        assert!(err.contains("weight above 0"), "{err}");
        let mut c = combo("coding", vec![step("alpha/m=0"), step("beta/m=0")]);
        c.strategy = Some("weighted".into());
        assert!(validate_combo(&c).is_err());
        // Zero members are fine when another carries the weight,
        // and unset weights default to 1.
        let mut c = combo("coding", Vec::new());
        c.providers = vec!["alpha/m=0".into(), "beta/m=2".into()];
        c.strategy = Some("weighted".into());
        assert!(validate_combo(&c).is_ok());
        let mut c = combo("coding", vec![step("alpha/m"), step("beta/m")]);
        c.strategy = Some("weighted".into());
        assert!(validate_combo(&c).is_ok());
    }

    #[test]
    fn an_unknown_strategy_is_rejected_before_it_is_stored() {
        let mut bad = combo("coding", vec![step("alpha/m")]);
        bad.strategy = Some("bogus".into());
        let err = validate_combo(&bad).expect_err("unknown strategy must be rejected");
        assert!(err.contains("unknown strategy"), "{err}");
        // Canonical names pass; collapsed legacy names are rejected
        // with the honest replacement named (saved combos keep
        // routing through migration, writes must spell it canonically).
        for ok in ["context-optimized", "smart", "priority", "round-robin"] {
            let mut good = combo("coding", vec![step("alpha/m")]);
            good.strategy = Some(ok.into());
            assert!(validate_combo(&good).is_ok(), "{ok}");
        }
        for legacy in [
            "cache-optimized",
            "quota-share",
            "decision",
            "fill-first",
            "auto",
        ] {
            let mut old = combo("coding", vec![step("alpha/m")]);
            old.strategy = Some(legacy.into());
            let err = validate_combo(&old).expect_err("legacy strategy must be rejected on write");
            assert!(err.contains("collapsed"), "{legacy}: {err}");
        }
        // Fusion stays rejected: it is a multi-call dispatch, not a name
        // this gateway can honour by ordering alone.
        let mut fusion = combo("coding", vec![step("alpha/m")]);
        fusion.strategy = Some("fusion".into());
        assert!(validate_combo(&fusion).is_err());
        // No strategy at all still means the priority default.
        let mut none = combo("coding", vec![step("alpha/m")]);
        none.strategy = None;
        assert!(validate_combo(&none).is_ok());
    }

    #[test]
    fn the_removed_default_model_is_rejected_and_never_reserialized() {
        let mut legacy = combo("coding", vec![step("alpha/m")]);
        legacy.default_model = Some("alpha/m".into());
        let err = validate_combo(&legacy).expect_err("inert field must be rejected");
        assert!(err.contains("default_model was removed"), "{err}");
        // A legacy stored row still loads, but the value never goes back
        // out on the wire or into combos.json.
        let parsed: ManagedCombo = serde_json::from_value(serde_json::json!({
            "name": "coding", "default_model": "alpha/m",
            "targets": [{"target": "alpha/m", "enabled": true}]
        }))
        .unwrap();
        let out = serde_json::to_value(&parsed).unwrap();
        assert!(out.get("default_model").is_none(), "{out}");
        // Absent / null / blank stays acceptable for older clients.
        let mut blank = combo("coding", vec![step("alpha/m")]);
        blank.default_model = Some("  ".into());
        assert!(validate_combo(&blank).is_ok());
    }

    #[test]
    fn a_step_pin_round_trips_through_dashboard_json() {
        // Canonical spelling out, camelCase + account aliases in.
        let parsed: ManagedCombo = serde_json::from_value(serde_json::json!({
            "name": "coding",
            "strategy": "priority",
            "targets": [
                {"target": "alpha/m", "connectionId": "conn-1", "enabled": true},
                {"target": "beta/m", "account_id": "conn-2", "enabled": true},
                {"target": "gamma/m", "enabled": true}
            ]
        }))
        .unwrap();
        assert_eq!(parsed.targets[0].connection_id.as_deref(), Some("conn-1"));
        assert_eq!(parsed.targets[1].connection_id.as_deref(), Some("conn-2"));
        assert_eq!(parsed.targets[2].connection_id, None);
        let out = serde_json::to_value(&parsed).unwrap();
        assert_eq!(out["targets"][0]["connection_id"], "conn-1");
        assert_eq!(out["targets"][1]["connection_id"], "conn-2");
        assert!(
            out["targets"][2].get("connection_id").is_none(),
            "an unpinned step stays unpinned on the wire: {out}"
        );
        let reparsed: ManagedCombo = serde_json::from_value(out).unwrap();
        assert_eq!(reparsed.targets[0].connection_id.as_deref(), Some("conn-1"));
    }

    #[test]
    fn a_step_pin_is_shape_validated_and_checked_against_connections() {
        let pinned = |pin: &str| {
            let mut target = step("alpha/m");
            target.connection_id = Some(pin.to_string());
            combo("coding", vec![target])
        };
        assert!(validate_combo(&pinned("conn-1")).is_ok());
        assert!(validate_combo(&pinned("  ")).is_err(), "blank pin");
        assert!(validate_combo(&pinned("conn 1")).is_err(), "whitespace pin");
        assert!(
            validate_combo(&pinned(&"x".repeat(201))).is_err(),
            "long pin"
        );

        let lookup = |pin: &str| match pin {
            "conn-alpha" => Some("alpha".to_string()),
            "conn-beta" => Some("beta".to_string()),
            _ => None,
        };
        let registered = |provider: &str| matches!(provider, "alpha" | "beta");
        assert!(validate_combo_pins(&pinned("conn-alpha"), lookup, registered).is_ok());
        let unknown = validate_combo_pins(&pinned("conn-gone"), lookup, registered)
            .expect_err("unknown pin must be refused on write");
        assert!(unknown.contains("unknown connection"), "{unknown}");
        let mismatch = validate_combo_pins(&pinned("conn-beta"), lookup, registered)
            .expect_err("a pin from another provider can never dispatch");
        assert!(mismatch.contains("targets provider 'alpha'"), "{mismatch}");
        // A step naming another combo skips the provider check: the pin
        // applies to expanded candidates, only matching ones can serve.
        let mut nested = step("other-combo");
        nested.connection_id = Some("conn-beta".to_string());
        assert!(validate_combo_pins(&combo("coding", vec![nested]), lookup, registered).is_ok());
    }

    #[test]
    fn an_account_subset_round_trips_and_is_validated() {
        let parsed: ManagedCombo = serde_json::from_value(serde_json::json!({
            "name": "coding",
            "targets": [
                {"target": "alpha/m", "allowedConnectionIds": ["conn-1", "conn-2"], "enabled": true},
                {"target": "beta/m", "enabled": true}
            ]
        }))
        .unwrap();
        assert_eq!(
            parsed.targets[0].allowed_connection_ids,
            vec!["conn-1", "conn-2"]
        );
        assert!(
            parsed.targets[1].allowed_connection_ids.is_empty(),
            "empty = unrestricted"
        );
        let out = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            out["targets"][0]["allowed_connection_ids"],
            serde_json::json!(["conn-1", "conn-2"])
        );
        assert!(
            out["targets"][1].get("allowed_connection_ids").is_none(),
            "unrestricted stays absent: {out}"
        );
        assert!(validate_combo(&parsed).is_ok());

        let subset = |ids: Vec<&str>| {
            let mut target = step("alpha/m");
            target.allowed_connection_ids = ids.into_iter().map(str::to_string).collect();
            combo("coding", vec![target])
        };
        assert!(validate_combo(&subset(vec!["conn-1"])).is_ok());
        assert!(
            validate_combo(&subset(vec!["  "])).is_err(),
            "blank subset id"
        );
        assert!(
            validate_combo(&subset(vec!["conn 1"])).is_err(),
            "whitespace subset id"
        );
        let too_many: Vec<String> = (0..=MAX_ALLOWED_CONNECTION_IDS)
            .map(|i| format!("c{i}"))
            .collect();
        let mut target = step("alpha/m");
        target.allowed_connection_ids = too_many;
        assert!(
            validate_combo(&combo("coding", vec![target])).is_err(),
            "subset cap"
        );

        // Pin vs subset on one step: explicit rejection, even when the
        // pin is a member of the subset.
        let mut both = step("alpha/m");
        both.connection_id = Some("conn-1".to_string());
        both.allowed_connection_ids = vec!["conn-1".to_string(), "conn-2".to_string()];
        let err = validate_combo(&combo("coding", vec![both]))
            .expect_err("pin + subset must be rejected");
        assert!(err.contains("keep only one"), "{err}");

        // Stateful checks cover every subset member.
        let lookup = |pin: &str| match pin {
            "conn-alpha" | "conn-alpha-2" => Some("alpha".to_string()),
            "conn-beta" => Some("beta".to_string()),
            _ => None,
        };
        let registered = |provider: &str| matches!(provider, "alpha" | "beta");
        assert!(validate_combo_pins(
            &subset(vec!["conn-alpha", "conn-alpha-2"]),
            lookup,
            registered
        )
        .is_ok());
        let unknown =
            validate_combo_pins(&subset(vec!["conn-alpha", "conn-gone"]), lookup, registered)
                .expect_err("unknown subset member must be refused on write");
        assert!(unknown.contains("allowed_connection_ids"), "{unknown}");
        let mismatch = validate_combo_pins(&subset(vec!["conn-beta"]), lookup, registered)
            .expect_err("a subset member from another provider can never dispatch");
        assert!(mismatch.contains("targets provider 'alpha'"), "{mismatch}");

        // Normalize trims and dedupes, preserving order.
        let mut saved = subset(vec![" conn-2 ", "conn-1", "conn-2", ""]);
        saved.normalize();
        assert_eq!(
            saved.targets[0].allowed_connection_ids,
            vec!["conn-2", "conn-1"]
        );
    }

    #[test]
    fn runtime_config_is_validated_and_round_trips_with_aliases() {
        let parsed: ManagedCombo = serde_json::from_value(serde_json::json!({
            "name": "coding",
            "description": "  prod chain  ",
            "maxRetries": 2,
            "retryDelayMs": 250,
            "failoverOn429": false,
            "targets": [{"target": "alpha/m", "enabled": true}]
        }))
        .unwrap();
        assert_eq!(parsed.max_retries, 2);
        assert_eq!(parsed.retry_delay_ms, 250);
        assert!(!parsed.failover_on_429);
        assert_eq!(parsed.description.as_deref(), Some("  prod chain  "));
        assert!(validate_combo(&parsed).is_ok());
        let runtime = parsed.runtime_config();
        assert!(runtime.should_retry(500, 1));
        assert!(runtime.should_retry(429, 0));
        assert!(!runtime.should_retry(500, 2), "retry budget spent");
        assert!(
            !runtime.should_retry(400, 0),
            "client errors are not retried"
        );
        assert!(runtime.stops_chain(429));
        assert!(!runtime.stops_chain(500));

        // Defaults preserve the historical behaviour exactly.
        let plain: ManagedCombo = serde_json::from_value(serde_json::json!({
            "name": "plain", "targets": [{"target": "alpha/m", "enabled": true}]
        }))
        .unwrap();
        assert_eq!(plain.runtime_config(), ComboRuntimeConfig::default());
        assert!(plain.failover_on_429);
        assert!(plain.description.is_none());

        for (field, value) in [
            ("max_retries", serde_json::json!(MAX_COMBO_RETRIES + 1)),
            (
                "retry_delay_ms",
                serde_json::json!(MAX_COMBO_RETRY_DELAY_MS + 1),
            ),
            (
                "description",
                serde_json::json!("x".repeat(MAX_COMBO_DESCRIPTION_CHARS + 1)),
            ),
        ] {
            let mut bad = combo("coding", vec![step("alpha/m")]);
            match field {
                "max_retries" => bad.max_retries = value.as_u64().unwrap() as u32,
                "retry_delay_ms" => bad.retry_delay_ms = value.as_u64().unwrap(),
                _ => bad.description = Some(value.as_str().unwrap().to_string()),
            }
            let err = validate_combo(&bad).expect_err("out-of-range runtime field");
            assert!(err.contains(field), "{err}");
        }
    }

    #[test]
    fn unknown_combo_fields_are_named_not_silently_dropped() {
        let unknown = unknown_combo_fields(&serde_json::json!({
            "name": "coding",
            "concurrency": 4,
            "budget": 100,
            "max_attempts": 3,
            "sticky": true,
            "max_retries": 1,
            "targets": [{"target": "alpha/m", "timeout_ms": 1000, "enabled": true}]
        }));
        assert_eq!(
            unknown,
            vec![
                "concurrency",
                "budget",
                "max_attempts",
                "sticky",
                "targets[0].timeout_ms"
            ]
        );
        assert!(unknown_combo_fields(&serde_json::json!({
            "name": "coding", "description": "d", "failoverOn429": false,
            "targets": [{"target": "alpha/m", "connectionId": "c1"}]
        }))
        .is_empty());
    }

    #[test]
    fn camel_case_aliases_canonicalize_onto_stored_snake_case() {
        // PATCH merge shape: stored canonical + patch camelCase used
        // to duplicate-field 400 on every advertised alias.
        let mut merged = serde_json::json!({
            "name": "x", "max_retries": 0, "retry_delay_ms": 0,
            "failover_on_429": true
        });
        let mut patch = serde_json::json!({
            "maxRetries": 2, "retryDelayMs": 250, "failoverOn429": false,
            "targets": [{"target": "alpha/m", "connectionId": "c1"}]
        });
        canonicalize_combo_aliases(&mut patch).unwrap();
        for (k, v) in patch.as_object().unwrap() {
            merged.as_object_mut().unwrap().insert(k.clone(), v.clone());
        }
        let combo: ManagedCombo = serde_json::from_value(merged).unwrap();
        assert_eq!(combo.max_retries, 2);
        assert_eq!(combo.retry_delay_ms, 250);
        assert!(!combo.failover_on_429);
        assert_eq!(combo.targets[0].connection_id.as_deref(), Some("c1"));
        // Conflicting spellings refuse, identical spellings pass.
        let mut conflict = serde_json::json!({"max_retries": 1, "maxRetries": 2});
        assert!(canonicalize_combo_aliases(&mut conflict).is_err());
        let mut same = serde_json::json!({"max_retries": 1, "retries": 1});
        canonicalize_combo_aliases(&mut same).unwrap();
        assert_eq!(same, serde_json::json!({"max_retries": 1}));
    }

    #[test]
    fn restore_if_unchanged_never_resurrects_or_clobbers() {
        let dir = tempfile::tempdir().unwrap();
        let store = ComboStore::new(dir.path());
        let prior = store
            .try_upsert(combo("keep", vec![step("alpha/m")]))
            .unwrap();
        let mut merged = prior.clone();
        merged.targets.push(step("beta/m"));
        let installed = store.try_upsert(merged).unwrap();
        // Current == installed: prior restored.
        assert!(store
            .restore_if_unchanged(&installed, Some(prior.clone()))
            .unwrap());
        assert_eq!(store.get("keep").unwrap().targets.len(), 1);
        // Operator edit after install: skipped, edit stands.
        let installed = store
            .try_upsert({
                let mut c = prior.clone();
                c.targets.push(step("beta/m"));
                c
            })
            .unwrap();
        let mut edited = installed.clone();
        edited.targets.push(step("gamma/m"));
        store.try_upsert(edited).unwrap();
        assert!(!store
            .restore_if_unchanged(&installed, Some(prior.clone()))
            .unwrap());
        assert_eq!(store.get("keep").unwrap().targets.len(), 3, "edit stands");
        // Operator delete after install: stays deleted.
        let installed2 = store.get("keep").unwrap();
        store.remove(&installed2.id).unwrap();
        assert!(!store
            .restore_if_unchanged(&installed2, Some(prior.clone()))
            .unwrap());
        assert!(store.get("keep").is_none(), "delete stands");
        // Created combo, current == installed: removed.
        let created = store
            .try_upsert(combo("new", vec![step("alpha/m")]))
            .unwrap();
        assert!(store.restore_if_unchanged(&created, None).unwrap());
        assert!(store.get("new").is_none());
        // Recreate same name, different id: untouched.
        let created = store
            .try_upsert(combo("new", vec![step("alpha/m")]))
            .unwrap();
        store.remove(&created.id).unwrap();
        let recreated = store
            .try_upsert(combo("new", vec![step("beta/m")]))
            .unwrap();
        assert_ne!(created.id, recreated.id);
        assert!(!store.restore_if_unchanged(&created, None).unwrap());
        assert!(store.get("new").is_some(), "recreated stands");
    }

    #[test]
    fn concurrent_combo_upserts_lose_nothing_and_persist_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(ComboStore::new(dir.path()));
        let mut handles = Vec::new();
        for i in 0..8 {
            let store = store.clone();
            handles.push(std::thread::spawn(move || {
                store.try_upsert(combo(&format!("c{i}"), vec![step("alpha/m")]))
            }));
        }
        for h in handles {
            h.join().unwrap().unwrap();
        }
        assert_eq!(store.list().len(), 8, "no upsert may be lost");
        let reloaded = ComboStore::new(dir.path());
        assert_eq!(reloaded.list().len(), 8, "disk holds every combo");
        // No torn-write temp files left behind.
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files cleaned up: {leftovers:?}");
    }

    #[test]
    fn a_failed_combo_or_quota_persist_is_an_error_and_rolls_back() {
        // combos.json / quotas.json as directories: the rename cannot land.
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("combos.json")).unwrap();
        std::fs::create_dir(dir.path().join("quotas.json")).unwrap();
        let combos = ComboStore::new(dir.path());
        let err = combos
            .try_upsert(combo("x", vec![step("alpha/m")]))
            .expect_err("persist failure must not report success");
        assert!(
            matches!(err, ComboUpsertError::Persist(_)),
            "persist failure must classify as Persist: {err}"
        );
        assert!(err.to_string().contains("persist"), "{err}");
        assert!(combos.list().is_empty(), "rolled back");

        let quotas = QuotaStore::new(dir.path());
        let err = quotas
            .try_upsert(QuotaOverride {
                provider: "alpha".into(),
                ..Default::default()
            })
            .expect_err("persist failure must not report success");
        assert!(err.contains("persist"), "{err}");
        assert!(quotas.list().is_empty(), "rolled back");
    }

    #[test]
    fn tags_survive_editor_round_trip_export_and_an_omitting_save() {
        let dir = tempfile::tempdir().unwrap();
        let store = ComboStore::new(dir.path());
        let mut tagged = combo("coding", vec![step("alpha/m")]);
        tagged.tags = vec![" team ".into(), "coding".into(), "team".into(), "".into()];
        let saved = store.try_upsert(tagged).unwrap();
        assert_eq!(saved.tags, vec!["team", "coding"], "normalized on store");

        // Editor round-trip: the managed JSON the editor hydrates from
        // carries the tags, and the payload it posts back (comma-split
        // tagsText) parses to the same list.
        let emitted = serde_json::to_value(&saved).unwrap();
        assert_eq!(emitted["tags"], serde_json::json!(["team", "coding"]));
        let editor_payload = serde_json::json!({
            "id": saved.id, "name": "coding", "strategy": "priority",
            "enabled": true,
            "tags": emitted["tags"].as_array().unwrap().iter()
                .map(|t| t.as_str().unwrap()).collect::<Vec<_>>().join(", ")
                .split(',').map(|s| s.trim()).filter(|s| !s.is_empty())
                .collect::<Vec<_>>(),
            "targets": [{"target": "alpha/m", "enabled": true}],
        });
        let reparsed: ManagedCombo = serde_json::from_value(editor_payload).unwrap();
        assert_eq!(reparsed.tags, vec!["team", "coding"]);

        // Export shape (the stored list, as combos.json / a backup carries
        // it) keeps the tags across a reload.
        let reloaded = ComboStore::new(dir.path());
        assert_eq!(reloaded.list()[0].tags, vec!["team", "coding"]);

        // A save that omits `tags` must not wipe them; an explicit empty
        // list (the editor's cleared field) still clears.
        let mut omitting: ManagedCombo = serde_json::from_value(serde_json::json!({
            "id": saved.id, "name": "coding",
            "targets": [{"target": "alpha/m", "enabled": true}],
        }))
        .unwrap();
        reloaded.preserve_omitted_tags(&mut omitting, false);
        assert_eq!(
            omitting.tags,
            vec!["team", "coding"],
            "omitted tags preserved"
        );
        let mut clearing = omitting.clone();
        clearing.tags = Vec::new();
        reloaded.preserve_omitted_tags(&mut clearing, true);
        assert!(clearing.tags.is_empty(), "explicit [] clears");
    }

    /// The legacy `providers` mirror follows the step order, so config readers
    /// and older clients keep seeing the chain the operator built.
    #[test]
    fn storing_steps_rewrites_the_legacy_provider_mirror() {
        let mut saved = combo(
            "  coding  ",
            vec![
                ComboTarget {
                    label: Some(" first ".into()),
                    ..step("alpha/m")
                },
                ComboTarget {
                    enabled: false,
                    ..step("beta/m")
                },
                step("gamma/m"),
            ],
        );
        saved.normalize();
        assert_eq!(saved.name, "coding");
        assert_eq!(saved.providers, vec!["alpha/m", "gamma/m"]);
        assert_eq!(saved.targets[0].label.as_deref(), Some("first"));
        assert_eq!(saved.member_specs(), vec!["alpha/m", "gamma/m"]);
        assert!(saved.target_for("gamma/m").is_some());
    }

    #[test]
    fn salvaged_combos_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("combos.json"),
            r#"[{"id":"a","name":"good","providers":["openai/gpt-4o"]},{"id":"b","name":7},{"id":"a","name":"dupe","providers":[]}]"#,
        )
        .unwrap();
        let store = ComboStore::new(dir.path());
        assert_eq!(store.list().len(), 1);
        drop(store);
        let restarted = ComboStore::new(dir.path());
        assert_eq!(restarted.list().len(), 1);
        assert_eq!(restarted.list()[0].name, "good");
    }

    #[test]
    fn unknown_future_combo_field_blocks_rewrite_and_internal_gate_caps_steps() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("combos.json"),
            r#"[{"id":"c1","name":"a","providers":["p/m"],"future_combo":1}]"#,
        )
        .unwrap();
        let store = ComboStore::new(dir.path());
        let mut combo = store.get("c1").unwrap();
        combo.description = Some("edited".into());
        let err = store.try_upsert(combo).unwrap_err();
        assert!(err.to_string().contains("future_combo"), "{err}");
        // File untouched: future field survives the refused PATCH.
        let text = std::fs::read_to_string(dir.path().join("combos.json")).unwrap();
        assert!(text.contains("future_combo"), "{text}");
        // Internal gate: >1024 steps rejected by try_upsert itself.
        let dir2 = tempfile::tempdir().unwrap();
        let store2 = ComboStore::new(dir2.path());
        let big = ManagedCombo {
            name: "big".into(),
            providers: (0..=MAX_COMBO_TARGETS).map(|i| format!("p{i}/m")).collect(),
            ..Default::default()
        };
        assert!(store2.try_upsert(big).is_err());
        // Legacy default_model is known-removed, not future: an
        // edit goes through and the rewrite drops it for good.
        let dir3 = tempfile::tempdir().unwrap();
        std::fs::write(
            dir3.path().join("combos.json"),
            r#"[{"id":"c1","name":"a","providers":["p/m"],"default_model":"p/m"}]"#,
        )
        .unwrap();
        let store3 = ComboStore::new(dir3.path());
        let mut legacy = store3.get("c1").unwrap();
        legacy.description = Some("edited".into());
        store3.try_upsert(legacy).unwrap();
        let text = std::fs::read_to_string(dir3.path().join("combos.json")).unwrap();
        assert!(!text.contains("default_model"), "{text}");
    }

    #[test]
    fn duplicate_combo_names_are_rejected_and_delete_removes_exactly_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = ComboStore::new(dir.path());
        let first = store
            .try_upsert(combo("coding", vec![step("alpha/m")]))
            .unwrap();
        // A second combo under the same name (even padded) is refused and
        // nothing is stored.
        let err = store
            .try_upsert(combo(" coding ", vec![step("beta/m")]))
            .expect_err("duplicate name must be rejected");
        assert!(
            matches!(err, ComboUpsertError::DuplicateName(_)),
            "duplicate must classify as a conflict, not a persist failure: {err}"
        );
        assert!(err.to_string().contains("already exists"), "{err}");
        assert_eq!(store.list().len(), 1);
        // Updating the same combo under its own name still works, as does
        // renaming it onto a free name.
        let mut update = first.clone();
        update.targets = vec![step("beta/m")];
        store.try_upsert(update).unwrap();
        let mut renamed = first.clone();
        renamed.name = "writing".into();
        store.try_upsert(renamed).unwrap();
        assert_eq!(store.list()[0].name, "writing");

        // Legacy duplicates already on disk: delete-by-name removes one
        // entry per call, never all of them.
        let legacy_dir = tempfile::tempdir().unwrap();
        let dup = |id: &str| {
            let mut c = combo("dup", vec![step("alpha/m")]);
            c.id = id.to_string();
            c
        };
        std::fs::write(
            legacy_dir.path().join("combos.json"),
            serde_json::to_string(&vec![dup("combo_a"), dup("combo_b")]).unwrap(),
        )
        .unwrap();
        let legacy = ComboStore::new(legacy_dir.path());
        assert_eq!(legacy.list().len(), 2);
        assert!(legacy.remove("dup").unwrap());
        assert_eq!(legacy.list().len(), 1, "exactly one deleted");
        assert!(legacy.remove("dup").unwrap());
        assert!(legacy.list().is_empty());
        assert!(!legacy.remove("dup").unwrap());
    }
    #[test]
    fn legacy_member_lists_are_capped_like_targets() {
        let mut c = combo("big", Vec::new());
        c.providers = (0..=MAX_COMBO_TARGETS).map(|i| format!("p{i}/m")).collect();
        assert!(validate_combo(&c).is_err());
        c.providers.truncate(MAX_COMBO_TARGETS);
        assert!(validate_combo(&c).is_ok());
        c.models = vec!["alpha/m".to_string()];
        assert!(validate_combo(&c).is_err(), "effective members capped");
        let mut tagged = combo("tagged", vec![step("alpha/m")]);
        tagged.tags = (0..=MAX_COMBO_TAGS).map(|i| format!("t{i}")).collect();
        assert!(validate_combo(&tagged).is_err());
        tagged.tags = vec!["bad\r\ntag".to_string()];
        assert!(validate_combo(&tagged).is_err());
        let mut described = combo("described", vec![step("alpha/m")]);
        described.description = Some("bad\u{202e}text".to_string());
        assert!(validate_combo(&described).is_err());
    }

    #[test]
    fn self_reference_spellings_and_cycles_are_rejected() {
        for spec in ["selfy", "selfy=2", "combo/selfy", "combo/selfy=2"] {
            assert!(
                validate_combo(&combo("selfy", vec![step(spec)])).is_err(),
                "{spec}"
            );
            let mut legacy = combo("selfy", Vec::new());
            legacy.providers = vec![spec.to_string()];
            assert!(validate_combo(&legacy).is_err(), "providers {spec}");
            let mut legacy = combo("selfy", Vec::new());
            legacy.models = vec![spec.to_string()];
            assert!(validate_combo(&legacy).is_err(), "models {spec}");
        }
        let dir = tempfile::tempdir().unwrap();
        let store = ComboStore::new(dir.path());
        store.try_upsert(combo("aa", vec![step("bb")])).unwrap();
        let err = store
            .try_upsert(combo("bb", vec![step("aa")]))
            .expect_err("cycle must be rejected");
        assert!(matches!(err, ComboUpsertError::Invalid(_)), "{err}");
        assert_eq!(store.list().len(), 1);
        store
            .try_upsert(combo("bb", vec![step("alpha/m")]))
            .unwrap();
        let mut update = store.get("aa").unwrap();
        update.targets = vec![step("bb")];
        store.try_upsert(update).unwrap();
    }
}
