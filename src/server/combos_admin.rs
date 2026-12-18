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
}

/// Step cap for one combo. The dashboard editor grows a row per step, and a
/// stored chain longer than this is a config mistake, not a routing plan.
pub const MAX_COMBO_TARGETS: usize = 64;

/// Combo names the built-in router owns: a stored combo may not shadow
/// `auto` / `auto/*` (`isReservedComboName`, `autoComboNames` @v3.8.55).
pub fn is_reserved_combo_name(name: &str) -> bool {
    let bare = name.strip_prefix("combo/").unwrap_or(name).trim();
    bare == "auto" || bare.starts_with("auto/") || crate::router::combo::AUTO_COMBO_NAMES.contains(&bare)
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
    // Write-time strategy check: an unknown name used to be stored and then
    // silently ordered as `priority`. Reject it here (the upsert handler
    // turns this into a 400); combos already on disk keep booting through
    // the load-time warn + `priority` fallback.
    if let Some(strategy) = combo.strategy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        if !crate::router::combo::is_known_strategy(strategy) {
            return Err(format!(
                "unknown strategy \"{strategy}\" (expected one of {})",
                crate::router::combo::accepted_strategy_names()
            ));
        }
    }
    if combo.targets.is_empty() && combo.providers.is_empty() && combo.models.is_empty() {
        return Err("a combo needs at least one provider or model".to_string());
    }
    if combo.targets.len() > MAX_COMBO_TARGETS {
        return Err(format!(
            "a combo accepts at most {MAX_COMBO_TARGETS} steps"
        ));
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
        if let Some(label) = &target.label {
            if label.chars().count() > 120 {
                return Err(format!("step {step} label is longer than 120 characters"));
            }
        }
        if let Some(schedule) = &target.schedule {
            schedule.validate().map_err(|e| format!("step {step}: {e}"))?;
        }
        if let Some(pin) = &target.connection_id {
            let pin = pin.trim();
            if pin.is_empty() {
                return Err(format!("step {step} connection_id must not be empty"));
            }
            if pin.chars().count() > 200 {
                return Err(format!(
                    "step {step} connection_id is longer than 200 characters"
                ));
            }
            if pin.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(format!(
                    "step {step} connection_id must not contain whitespace or control characters"
                ));
            }
        }
    }
    Ok(())
}

/// Write-time pin check against the live connection store.
///
/// [`validate_combo`] is pure shape validation; this is the stateful half
/// the upsert handler runs before storing: a pin must name a connection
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
        let Some(pin) = target
            .connection_id
            .as_deref()
            .map(str::trim)
            .filter(|pin| !pin.is_empty())
        else {
            continue;
        };
        let step = index + 1;
        let Some(provider) = connection_provider(pin) else {
            return Err(format!(
                "step {step} pins unknown connection_id '{pin}'"
            ));
        };
        let spec = target.target.trim();
        let spec = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec);
        let target_provider = spec.split('/').next().unwrap_or(spec);
        if is_registered_provider(target_provider) && provider != target_provider {
            return Err(format!(
                "step {step} pins connection '{pin}' of provider '{provider}', but the step targets provider '{target_provider}'"
            ));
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
    /// priority | round-robin | fill-first | weighted | random | least-used |
    /// p2c | cost-optimized | lkgp | auto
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
    #[serde(default)]
    pub default_model: Option<String>,
    /// context-handoff / thinking badges shown on the row
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub created_at_ms: u128,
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
                .map(|t| t.target.clone())
                .collect();
        }
        let mut specs = self.providers.clone();
        specs.extend(self.models.iter().cloned());
        specs
    }

    /// Trim the operator's input and keep the legacy `providers` mirror in
    /// step order, so config readers and older clients still see the chain.
    fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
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
        }
        self.targets.retain(|t| !t.target.is_empty());
        if !self.targets.is_empty() {
            self.providers = self.member_specs();
        }
    }

    /// Metadata attached to one member, matched on its spec string.
    pub fn target_for(&self, spec: &str) -> Option<&ComboTarget> {
        self.targets.iter().find(|t| t.target == spec)
    }

    /// Deterministic strategies keep a fixed order; the rest are smart routers.
    pub fn is_deterministic(&self) -> bool {
        crate::router::combo::is_deterministic_strategy(
            self.strategy.as_deref().unwrap_or("priority"),
        )
    }
}

pub struct ComboStore {
    combos: RwLock<Vec<ManagedCombo>>,
    path: PathBuf,
}

impl ComboStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("combos.json");
        let combos = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<ManagedCombo>>(&t).ok())
            .unwrap_or_default();
        // Stored combos predate write-time strategy validation (or were
        // hand-edited): warn and keep booting — ordering falls back to
        // `priority` for the unknown name, the stored value stays visible
        // so the operator can fix it in the dashboard.
        for combo in &combos {
            if let Some(strategy) = combo.strategy.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !crate::router::combo::is_known_strategy(strategy) {
                    tracing::warn!(
                        combo = %combo.name,
                        strategy,
                        "stored combo has an unknown strategy; ordering falls back to priority until it is fixed"
                    );
                }
            }
        }
        Self { combos: RwLock::new(combos), path }
    }

    fn persist(&self, list: &[ManagedCombo]) -> Result<(), String> {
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
        let mut list = self.combos.write().unwrap_or_else(|e| e.into_inner());
        let backup = list.clone();
        let Some(out) = apply(&mut list) else {
            return Ok(None);
        };
        if let Err(e) = self.persist(&list) {
            *list = backup;
            return Err(e);
        }
        Ok(Some(out))
    }

    pub fn list(&self) -> Vec<ManagedCombo> {
        self.combos.read().unwrap_or_else(|e| e.into_inner()).clone()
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

    pub fn try_upsert(&self, mut combo: ManagedCombo) -> Result<ManagedCombo, String> {
        combo.normalize();
        if combo.id.is_empty() {
            combo.id = format!("combo_{}", crate::server::security::random_id(8));
        }
        if combo.created_at_ms == 0 {
            combo.created_at_ms = crate::server::security::now_ms();
        }
        let saved = self
            .mutate(|list| {
                match list.iter_mut().find(|c| c.id == combo.id) {
                    Some(slot) => *slot = combo.clone(),
                    None => list.push(combo.clone()),
                }
                Some(combo)
            })?
            .expect("upsert always applies");
        Ok(saved)
    }

    pub fn remove(&self, id: &str) -> Result<bool, String> {
        Ok(self
            .mutate(|list| {
                let before = list.len();
                list.retain(|c| c.id != id && c.name != id);
                (list.len() != before).then_some(())
            })?
            .is_some())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool, String> {
        Ok(self
            .mutate(|list| {
                let combo = list.iter_mut().find(|x| x.id == id || x.name == id)?;
                combo.enabled = enabled;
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
    /// request/token ceiling used to derive the severity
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

pub struct QuotaStore {
    overrides: RwLock<Vec<QuotaOverride>>,
    path: PathBuf,
}

impl QuotaStore {
    pub fn new(data_dir: &Path) -> Self {
        let path = data_dir.join("quotas.json");
        let overrides = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Vec<QuotaOverride>>(&t).ok())
            .unwrap_or_default();
        Self { overrides: RwLock::new(overrides), path }
    }

    fn persist(&self, list: &[QuotaOverride]) -> Result<(), String> {
        // Atomic replace, same reasoning as ComboStore::persist: a torn
        // quotas.json parses as "no overrides" on the next boot.
        let text = serde_json::to_string_pretty(list)
            .map_err(|e| format!("failed to serialize quota overrides: {e}"))?;
        crate::write_secret_file(&self.path, &text).map_err(|e| {
            format!("failed to persist quota overrides to {}: {e}", self.path.display())
        })
    }

    pub fn list(&self) -> Vec<QuotaOverride> {
        self.overrides.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn try_upsert(&self, mut o: QuotaOverride) -> Result<QuotaOverride, String> {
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
        }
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
        assert!(validate_combo(&combo("coding", Vec::new())).is_err(), "a combo needs a member");
        assert!(validate_combo(&combo("coding", vec![step("  ")])).is_err());
        let heavy = ComboTarget { weight: 101.0, ..step("alpha/m") };
        assert!(validate_combo(&combo("coding", vec![heavy])).is_err());
        let long_label = ComboTarget { label: Some("x".repeat(121)), ..step("alpha/m") };
        assert!(validate_combo(&combo("coding", vec![long_label])).is_err());
        let mut too_many = Vec::new();
        for _ in 0..MAX_COMBO_TARGETS + 1 {
            too_many.push(step("alpha/m"));
        }
        assert!(validate_combo(&combo("coding", too_many)).is_err());
        assert!(validate_combo(&combo("coding", vec![step("alpha/m")])).is_ok());
    }

    #[test]
    fn an_unknown_strategy_is_rejected_before_it_is_stored() {
        let mut bad = combo("coding", vec![step("alpha/m")]);
        bad.strategy = Some("bogus".into());
        let err = validate_combo(&bad).expect_err("unknown strategy must be rejected");
        assert!(err.contains("unknown strategy"), "{err}");
        // TS-parity aliases and canonical names pass.
        for ok in ["cache-optimized", "quota-weighted", "reset-aware", "context-optimized", "smart", "decision"] {
            let mut good = combo("coding", vec![step("alpha/m")]);
            good.strategy = Some(ok.into());
            assert!(validate_combo(&good).is_ok(), "{ok}");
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
        assert!(validate_combo(&pinned(&"x".repeat(201))).is_err(), "long pin");

        let lookup = |pin: &str| match pin {
            "conn-alpha" => Some("alpha".to_string()),
            "conn-beta" => Some("beta".to_string()),
            _ => None,
        };
        let registered = |provider: &str| matches!(provider, "alpha" | "beta");
        assert!(validate_combo_pins(&pinned("conn-alpha"), lookup, registered).is_ok());
        let unknown = validate_combo_pins(&pinned("conn-gone"), lookup, registered)
            .expect_err("unknown pin must be refused on write");
        assert!(unknown.contains("unknown connection_id"), "{unknown}");
        let mismatch = validate_combo_pins(&pinned("conn-beta"), lookup, registered)
            .expect_err("a pin from another provider can never dispatch");
        assert!(mismatch.contains("targets provider 'alpha'"), "{mismatch}");
        // A step naming another combo skips the provider check: the pin
        // applies to expanded candidates, only matching ones can serve.
        let mut nested = step("other-combo");
        nested.connection_id = Some("conn-beta".to_string());
        assert!(
            validate_combo_pins(&combo("coding", vec![nested]), lookup, registered).is_ok()
        );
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
        assert!(err.contains("persist"), "{err}");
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

    /// The legacy `providers` mirror follows the step order, so config readers
    /// and older clients keep seeing the chain the operator built.
    #[test]
    fn storing_steps_rewrites_the_legacy_provider_mirror() {
        let mut saved = combo(
            "  coding  ",
            vec![
                ComboTarget { label: Some(" first ".into()), ..step("alpha/m") },
                ComboTarget { enabled: false, ..step("beta/m") },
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
}
