//! Per-account quota emulation: bounded counters, configurable windows.
//!
//! This module answers two questions before a request is dispatched:
//! "does this account still have budget?" ([`QuotaTracker::check`]) and
//! "charge one request against it" ([`QuotaTracker::acquire`] -> an owned
//! `Arc<Permit>`, settled exactly once with `Permit::release`, which is where
//! token usage lands). The permit is `'static`: a streaming response moves a
//! clone into its pump, so the in-flight slot and the token charge stay open
//! for the whole stream instead of being released when the headers arrive.
//! Non-streamed requests additionally reserve their estimated tokens at
//! admission ([`QuotaTracker::try_acquire_with_reservation`]) and settle the
//! difference against actual usage, so a concurrent burst cannot all pass a
//! token check that none of them has been charged for yet.
//!
//! Layout mirrors the operator's contract:
//!
//! * [`LimitSet`] carries the ten contracted limits (RPS/TPS/RPM/TPM/RPH/TPH/
//!   RPW/TPW/RPMONTH/TPMONTH) plus RPD/TPD: the contract's fixed daily window
//!   test needs a day-sized limit, and no contracted field models one. Both
//!   extra fields are serde-defaulted, so the contracted document shape keeps
//!   parsing unchanged.
//!
//!   Every limit is optional; an empty set means the provider is
//!   unconfigured and therefore always allowed, which is the fail-open
//!   behaviour of `src/lib/quota/quotaScheduler.ts:50-54@v3.8.55`.
//! * [`LimitWindows`] picks a [`WindowMode`] per limit: `Rolling` (last N
//!   seconds) or `Fixed { anchor_minute, anchor_weekday }` (a calendar bucket
//!   offset by the anchor, the same "grid keyed by window start" model as
//!   `src/lib/quota/providerQuotaState.ts:11-12@v3.8.55`, computed the way
//!   `:64-66@v3.8.55` does). `anchor_weekday` pins the weekly grid to a real
//!   weekday ("resets Monday 09:00"); absent keeps the epoch-anchored grid, so
//!   documents written before it existed bucket exactly as they did.
//! * [`QuotaLimits`] holds provider defaults plus per-account overrides and is
//!   persisted atomically to `$DATA_DIR/quota-limits.json`.
//! * [`QuotaPool`]s group connections (provider keys) under one shared
//!   budget: admission charges the account's own set *and* every enabled
//!   pool containing it, atomically, and selection headroom is the min
//!   across both. A limit set's `unit` says what its token-side (`t*`)
//!   budgets measure — `tokens` (default), `requests`, `neurons`, or
//!   `usd`; neuron/usd sets convert settled tokens through the operator's
//!   `units_per_1k_tokens` rate and count in milli-units internally, so
//!   a `tpd: 10000, unit: neurons` pool is a shared 10k-neuron day.
//! * [`QuotaTracker`] keeps *bounded* counters per account: no event log, no
//!   per-request timestamp vector. Bucket rings (one bucket past the window
//!   span, so an entry is never forgotten before its window has fully
//!   elapsed — it may linger less than one bucket width past it) plus one
//!   monthly counter cover every configured limit, separately for requests
//!   and tokens (each limit owns its own ring, so request and token budgets
//!   cannot drift into each other).
//! * Permits are generation-stamped. A quota reset, or a limit shape change
//!   (window mode/anchor removed or altered), bumps the account generation
//!   and zeroes the in-flight count; a permit from the old generation then
//!   settles as a no-op instead of decrementing the new generation's slots
//!   or resurrecting its counters.
//!
//! Time is always injected (`now_ms: u64`) — nothing in the accounting path
//! calls the clock itself, the same discipline as
//! `open-sse/services/combo/quotaShareInflight.ts:196-198@v3.8.55`.
//!
//! Chart of which storage backs which limit:
//!
//! ```text
//! limit       window    rolling storage            fixed storage
//! rps/tps     1s        101 x 10ms buckets         1 bucket of 1s, anchored
//! rpm/tpm     1m        601 x 100ms buckets        1 bucket of 60s
//! rph/tph     1h        361 x 10s buckets          1 bucket of 3600s
//! rpd/tpd     1d        145 x 10m buckets          1 bucket of 1d
//! rpw/tpw     7d        169 x 1h buckets           1 bucket of 7d
//! rp/tp_month 1 month   1 monthly counter          1 month cycle, day anchored
//! ```
//!
//! Deliberate divergences from upstream, all documented in place:
//!
//! * A fixed window rolls over at `now >= window_end`; upstream compares
//!   `now > windowReset` (`src/lib/quota/providerQuotaState.ts:86@v3.8.55`),
//!   which keeps the first instant of a new bucket charged to the old one.
//! * Monthly limits are UTC calendar months (optionally day-anchored), not the
//!   fixed 30-day window upstream uses (`src/lib/quota/dimensions.ts:74@v3.8.55`).
//! * In-flight is capped at 1 whenever RPS or TPS exists, with no per-request
//!   lease vector; the bound comes from the cap rather than from an expiry
//!   queue (`open-sse/services/combo/quotaShareInflight.ts:233@v3.8.55`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};

/// File (under `$DATA_DIR`) holding the [`QuotaLimits`] document.
pub const FILE_NAME: &str = "quota-limits.json";
/// Semantic restore validation for this store's persisted document.
pub fn validate_persisted_document(text: &str) -> Result<(), String> {
    serde_json::from_str::<PersistedUsage>(text).map(|_| ()).map_err(|e| e.to_string())
}

/// File holding persisted per-account usage counters (bucket rings), so
/// budgets/pacing are not blind for the first window after a restart.
pub const USAGE_FILE_NAME: &str = "quota-usage.json";
const MAX_PERSISTED_ACCOUNTS: usize = 4096;
const MAX_USAGE_FILE_BYTES: u64 = 16 * 1024 * 1024;
const SAVE_THROTTLE_MS: u64 = crate::SAVE_THROTTLE_MS;

/// Wall clock in epoch milliseconds.
///
/// Only used by the conveniences that do not take an explicit `now_ms`
/// (`Permit::release`, `Permit::drop`); every accounting decision accepts an
/// injected timestamp so tests never depend on the clock.
pub fn now_ms() -> u64 {
    // Max-seen clamp: quota windows are wall-clock buckets, so a clock
    // rollback (NTP step, VM resume, operator change) would otherwise
    // re-open spent windows and let the same budget be spent again, and
    // oscillation could reset them repeatably. Time only moves forward
    // for accounting; a forward jump still ages buckets out normally.
    static MAX_SEEN_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let wall = crate::time::now_ms();
    MAX_SEEN_MS.fetch_max(wall, Ordering::Relaxed).max(wall)
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// How a limit's window is measured.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowMode {
    /// Trailing window ending at "now".
    #[default]
    Rolling,
    /// Calendar bucket of the limit's natural size, offset by the anchor.
    ///
    /// For sub-monthly limits `anchor_minute` is minutes past UTC midnight
    /// (540 = 09:00 UTC, and the 09:00 boundary repeats for every window
    /// size). For monthly limits it is read as a day-of-month, clamped to
    /// 1..=28 so every month has that day.
    #[serde(rename_all = "camelCase")]
    Fixed {
        #[serde(alias = "anchor_minute")]
        anchor_minute: u32,
        /// Weekday a **weekly** bucket starts on (0 = Sunday, 6 = Saturday).
        ///
        /// Without it the 7-day grid is anchored at the epoch, which was a
        /// Thursday: "resets Monday 09:00" was not expressible. Absent keeps
        /// that epoch grid, so every document written before this field
        /// existed parses and buckets exactly as it did. Ignored by every
        /// window size other than [`Window::Week`].
        #[serde(default, alias = "anchor_weekday")]
        anchor_weekday: Option<u8>,
    },
}

/// Per-limit window selection, parallel to the fields of [`LimitSet`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitWindows {
    pub rps: WindowMode,
    pub tps: WindowMode,
    pub rpm: WindowMode,
    pub tpm: WindowMode,
    pub rph: WindowMode,
    pub tph: WindowMode,
    pub rpd: WindowMode,
    pub tpd: WindowMode,
    pub rpw: WindowMode,
    pub tpw: WindowMode,
    pub rp_month: WindowMode,
    pub tp_month: WindowMode,
}

/// What a limit set's token-side (`t*`) budgets measure. The request-side
/// (`r*`) budgets always count requests. Absent in a stored document =
/// `tokens`, the historic meaning, so old documents parse unchanged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuotaUnit {
    #[default]
    Tokens,
    Requests,
    Neurons,
    Usd,
}

impl QuotaUnit {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "tokens" | "token" => Some(Self::Tokens),
            "requests" | "request" | "req" => Some(Self::Requests),
            "neurons" | "neuron" => Some(Self::Neurons),
            "usd" | "dollars" | "dollar" | "$" => Some(Self::Usd),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tokens => "tokens",
            Self::Requests => "requests",
            Self::Neurons => "neurons",
            Self::Usd => "usd",
        }
    }

    /// Converted units are counted in milli-units so fractional neuron /
    /// dollar charges keep three decimals of precision in u64 counters.
    pub fn milli_scaled(self) -> bool {
        matches!(self, Self::Neurons | Self::Usd)
    }
}

/// Budgets for one provider default, one account override, or one pool.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LimitSet {
    pub rps: Option<u64>,
    pub tps: Option<u64>,
    pub rpm: Option<u64>,
    pub tpm: Option<u64>,
    pub rph: Option<u64>,
    pub tph: Option<u64>,
    /// Daily budgets. The design contract enumerates the other ten limits; a
    /// fixed daily window anchored at 09:00 is only expressible with a day
    /// sized limit, so RPD/TPD exist as an additive extension (serde default,
    /// absent = unset).
    pub rpd: Option<u64>,
    pub tpd: Option<u64>,
    pub rpw: Option<u64>,
    pub tpw: Option<u64>,
    #[serde(alias = "rp_month")]
    pub rp_month: Option<u64>,
    #[serde(alias = "tp_month")]
    pub tp_month: Option<u64>,
    /// Window mode for each limit above; absent means [`WindowMode::Rolling`].
    pub windows: LimitWindows,
    /// What the `t*` budgets measure (see [`QuotaUnit`]).
    #[serde(default, skip_serializing_if = "is_default_unit")]
    pub unit: QuotaUnit,
    /// Conversion rate for `neurons`/`usd` units: units charged per
    /// 1,000 settled (or reserved) tokens. Required (> 0) when the unit
    /// is converted and any `t*` budget is set; ignored otherwise.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "units_per_1k_tokens"
    )]
    pub units_per_1k_tokens: Option<f64>,
}

fn is_default_unit(unit: &QuotaUnit) -> bool {
    *unit == QuotaUnit::Tokens
}

impl LimitSet {
    /// Validate unit + anchor metadata. Anchors are UTC only
    /// (Pedro's call): out-of-range anchors are errors, never
    /// silently modulo/clamped into a different reset time.
    pub fn validate_unit(&self, label: &str) -> Result<(), String> {
        for (name, mode, monthly, weekly) in [
            ("rps", self.windows.rps, false, false),
            ("tps", self.windows.tps, false, false),
            ("rpm", self.windows.rpm, false, false),
            ("tpm", self.windows.tpm, false, false),
            ("rph", self.windows.rph, false, false),
            ("tph", self.windows.tph, false, false),
            ("rpd", self.windows.rpd, false, false),
            ("tpd", self.windows.tpd, false, false),
            ("rpw", self.windows.rpw, false, true),
            ("tpw", self.windows.tpw, false, true),
            ("rpMonth", self.windows.rp_month, true, false),
            ("tpMonth", self.windows.tp_month, true, false),
        ] {
            if let WindowMode::Fixed {
                anchor_minute,
                anchor_weekday,
            } = mode
            {
                if monthly {
                    if !(1..=28).contains(&anchor_minute) {
                        return Err(format!(
                            "{label}: {name} anchorMinute is a UTC day-of-month 1..=28, got {anchor_minute}"
                        ));
                    }
                } else if anchor_minute > 1439 {
                    return Err(format!(
                        "{label}: {name} anchorMinute must be 0..=1439 (minutes past UTC midnight), got {anchor_minute}"
                    ));
                }
                if let Some(weekday) = anchor_weekday {
                    if !weekly {
                        return Err(format!(
                            "{label}: {name} anchorWeekday only applies to weekly windows"
                        ));
                    }
                    if weekday > 6 {
                        return Err(format!(
                            "{label}: {name} anchorWeekday must be 0 (Sunday) ..= 6 (Saturday), got {weekday}"
                        ));
                    }
                }
            }
        }
        if let Some(rate) = self.units_per_1k_tokens {
            if !rate.is_finite() || rate <= 0.0 || rate > 1_000_000.0 {
                return Err(format!(
                    "{label}: units_per_1k_tokens must be a finite number in (0, 1000000], got {rate}"
                ));
            }
        }
        let has_token_budget = self.tps.is_some()
            || self.tpm.is_some()
            || self.tph.is_some()
            || self.tpd.is_some()
            || self.tpw.is_some()
            || self.tp_month.is_some();
        if self.unit.milli_scaled() && has_token_budget && self.units_per_1k_tokens.is_none() {
            return Err(format!(
                "{label}: unit '{}' with a token-side budget requires units_per_1k_tokens (units per 1000 tokens)",
                self.unit.as_str()
            ));
        }
        Ok(())
    }

    /// True when no budget is configured (everything allowed).
    pub fn is_empty(&self) -> bool {
        self.rps.is_none()
            && self.tps.is_none()
            && self.rpm.is_none()
            && self.tpm.is_none()
            && self.rph.is_none()
            && self.tph.is_none()
            && self.rpd.is_none()
            && self.tpd.is_none()
            && self.rpw.is_none()
            && self.tpw.is_none()
            && self.rp_month.is_none()
            && self.tp_month.is_none()
    }
}

/// One member of a [`QuotaPool`]: a managed connection (provider key).
/// `provider` may be omitted when the connection id is unambiguous — ids
/// are unique across providers — and is then matched on id alone. The
/// config/env credential of a provider joins a pool as
/// `{provider: "<id>", connection_id: "<id>"}` (its quota key is the
/// provider id).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PoolMember {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(alias = "connection_id")]
    pub connection_id: String,
}

impl PoolMember {
    pub fn matches(&self, provider: &str, account_key: &str) -> bool {
        self.connection_id == account_key
            && self
                .provider
                .as_deref()
                .is_none_or(|member_provider| member_provider == provider)
    }
}

/// A shared budget over a group of connections: every member's admitted
/// request charges the pool counters as well as its own, so the group
/// stops at the pool ceiling no matter which member spent it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuotaPool {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub members: Vec<PoolMember>,
    pub limits: LimitSet,
    #[serde(default = "pool_enabled_default")]
    pub enabled: bool,
}

fn pool_enabled_default() -> bool {
    true
}

impl Default for QuotaPool {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            members: Vec::new(),
            limits: LimitSet::default(),
            enabled: true,
        }
    }
}

/// Pool/member caps: a pool is an operator grouping, not a roster dump.
pub const MAX_POOLS: usize = 128;
pub const MAX_POOL_MEMBERS: usize = 256;

impl QuotaPool {
    pub fn contains(&self, provider: &str, account_key: &str) -> bool {
        self.enabled
            && self
                .members
                .iter()
                .any(|member| member.matches(provider, account_key))
    }

    /// Shape validation for write paths (CRUD + limits document).
    pub fn validate(&self) -> Result<(), String> {
        let id = self.id.trim();
        if id.is_empty() || id.chars().count() > 64 {
            return Err("pool id must be 1..=64 characters".to_string());
        }
        if !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(format!(
                "pool id '{id}' may only contain letters, digits, '-', '_' and '.'"
            ));
        }
        if self.name.chars().count() > 120 {
            return Err(format!("pool '{id}' name is longer than 120 characters"));
        }
        if self.members.is_empty() {
            return Err(format!("pool '{id}' needs at least one member"));
        }
        if self.members.len() > MAX_POOL_MEMBERS {
            return Err(format!(
                "pool '{id}' has {} members, at most {MAX_POOL_MEMBERS} allowed",
                self.members.len()
            ));
        }
        let mut seen: Vec<(Option<&str>, &str)> = Vec::new();
        for member in &self.members {
            let connection_id = member.connection_id.trim();
            if connection_id.is_empty() || connection_id.chars().count() > 200 {
                return Err(format!(
                    "pool '{id}' member connection_id must be 1..=200 characters"
                ));
            }
            if let Some(provider) = &member.provider {
                if provider.trim().is_empty() || provider.chars().count() > 100 {
                    return Err(format!(
                        "pool '{id}' member provider must be 1..=100 characters"
                    ));
                }
            }
            let key = (member.provider.as_deref(), connection_id);
            if seen.contains(&key) {
                return Err(format!("pool '{id}' lists member '{connection_id}' twice"));
            }
            seen.push(key);
        }
        self.limits.validate_unit(&format!("pool '{id}'"))
    }
}

/// The persisted quota document.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct QuotaLimits {
    /// Provider-level defaults, keyed by provider id.
    pub provider_defaults: HashMap<String, LimitSet>,
    /// Per-account budgets, keyed by account connection id.
    pub accounts: HashMap<String, LimitSet>,
    /// Shared budgets over groups of connections.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pools: Vec<QuotaPool>,
    /// Suggested wait for a caller that got [`Verdict::Busy`].
    pub queue_wait_ms: u64,
}

impl Default for QuotaLimits {
    fn default() -> Self {
        Self {
            provider_defaults: HashMap::new(),
            accounts: HashMap::new(),
            pools: Vec::new(),
            queue_wait_ms: 5_000,
        }
    }
}

/// Report unknown fields inside one stored [`LimitSet`] object
/// (including its `windows` modes and `fixed` anchors), labelled
/// under `prefix`, for the persist guard in [`QuotaLimits::save`].
/// Known includes every alias spelling, so an aliased set still
/// persists and normalises.
fn report_unknown_limit_set_fields(
    object: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
    report: &mut dyn FnMut(String),
) {
    const KNOWN: &[&str] = &[
        "rps",
        "tps",
        "rpm",
        "tpm",
        "rph",
        "tph",
        "rpd",
        "tpd",
        "rpw",
        "tpw",
        "rpMonth",
        "tpMonth",
        "rp_month",
        "tp_month",
        "windows",
        "unit",
        "unitsPer1kTokens",
        "units_per_1k_tokens",
    ];
    crate::report_unknown_keys(object, prefix, KNOWN, &mut *report);
    if let Some(windows) = object.get("windows").and_then(|v| v.as_object()) {
        let windows_prefix = format!("{prefix}.windows");
        crate::report_unknown_keys(
            windows,
            &windows_prefix,
            &[
                "rps", "tps", "rpm", "tpm", "rph", "tph", "rpd", "tpd", "rpw", "tpw", "rpMonth",
                "tpMonth",
            ],
            &mut *report,
        );
        for (field, mode) in windows {
            if let Some(variants) = mode.as_object() {
                for (variant, body) in variants {
                    if variant == "fixed" {
                        if let Some(body) = body.as_object() {
                            crate::report_unknown_keys(
                                body,
                                &format!("{windows_prefix}.{field}.fixed"),
                                &[
                                    "anchorMinute",
                                    "anchorWeekday",
                                    "anchor_minute",
                                    "anchor_weekday",
                                ],
                                &mut *report,
                            );
                        }
                    } else {
                        report(format!("{windows_prefix}.{field}.{variant}"));
                    }
                }
            }
        }
    }
}

impl QuotaLimits {
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join(FILE_NAME)
    }

    /// Load the document; a missing file means "no limits". A corrupt
    /// file also fails open to no limits, but is quarantined first —
    /// silently treating it as empty would let the next save overwrite
    /// the operator's limits document with no trace of what was lost.
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path_in(data_dir);
        let Ok(text) = crate::read_regular_file_to_string(&path) else {
            return Self::default();
        };
        // Per-entry/field salvage: one bad field must not erase every
        // limit (fail-open for the whole document). Valid siblings
        // survive; only the invalid field/entry is dropped, and the
        // original is quarantined when anything was dropped.
        let parsed: Result<serde_json::Value, _> = serde_json::from_str(&text);
        let Ok(mut document) = parsed else {
            let quarantine = path.with_extension(format!("json.corrupt-{}", now_ms()));
            let _ = std::fs::rename(&path, &quarantine);
            tracing::warn!(
                quarantined = %quarantine.display(),
                "quota limits unparseable; quarantined, starting with no limits"
            );
            return Self::default();
        };
        let mut dropped = false;
        fn salvage_set(value: &mut serde_json::Value, dropped: &mut bool) {
            let Some(object) = value.as_object_mut() else {
                *value = serde_json::json!({});
                *dropped = true;
                return;
            };
            const KNOWN: &[&str] = &[
                "rps",
                "tps",
                "rpm",
                "tpm",
                "rph",
                "tph",
                "rpd",
                "tpd",
                "rpw",
                "tpw",
                "rpMonth",
                "tpMonth",
                "rp_month",
                "tp_month",
                "windows",
                "unit",
                "unitsPer1kTokens",
                "units_per_1k_tokens",
            ];
            let keys: Vec<String> = object.keys().cloned().collect();
            for key in keys {
                if !KNOWN.contains(&key.as_str()) {
                    object.remove(&key);
                    *dropped = true;
                    continue;
                }
                let invalid = match key.as_str() {
                    "windows" => {
                        serde_json::from_value::<LimitWindows>(object[&key].clone()).is_err()
                    }
                    "unit" => serde_json::from_value::<QuotaUnit>(object[&key].clone()).is_err(),
                    "unitsPer1kTokens" | "units_per_1k_tokens" => object[&key]
                        .as_f64()
                        .is_none_or(|rate| !rate.is_finite() || rate <= 0.0),
                    _ => !(object[&key].is_null() || object[&key].as_u64().is_some()),
                };
                if invalid {
                    object.remove(&key);
                    *dropped = true;
                }
            }
        }
        if let Some(object) = document.as_object_mut() {
            for section in ["providerDefaults", "accounts"] {
                if let Some(entries) = object
                    .get_mut(section)
                    .and_then(|value| value.as_object_mut())
                {
                    for entry in entries.values_mut() {
                        salvage_set(entry, &mut dropped);
                    }
                }
            }
            if let Some(pools) = object
                .get_mut("pools")
                .and_then(|value| value.as_array_mut())
            {
                for pool in pools.iter_mut() {
                    if let Some(limits) = pool.get_mut("limits") {
                        salvage_set(limits, &mut dropped);
                    }
                }
            }
        }
        let mut limits: Self = match serde_json::from_value(document) {
            Ok(limits) => limits,
            Err(error) => {
                let quarantine = path.with_extension(format!("json.corrupt-{}", now_ms()));
                let _ = std::fs::rename(&path, &quarantine);
                tracing::warn!(
                    %error,
                    quarantined = %quarantine.display(),
                    "quota limits corrupt; quarantined, starting with no limits"
                );
                return Self::default();
            }
        };
        let sanitize = |set: &mut LimitSet| {
            for slot in [
                &mut set.rps,
                &mut set.tps,
                &mut set.rpm,
                &mut set.tpm,
                &mut set.rph,
                &mut set.tph,
                &mut set.rpd,
                &mut set.tpd,
                &mut set.rpw,
                &mut set.tpw,
                &mut set.rp_month,
                &mut set.tp_month,
            ] {
                if *slot == Some(0) {
                    *slot = None;
                }
            }
        };
        // Drop entries that fail validation (bad anchors/unit/pool)
        // individually instead of the whole document.
        limits.provider_defaults.retain(|provider, set| {
            sanitize(set);
            let ok = set.validate_unit(&format!("provider '{provider}'")).is_ok();
            dropped |= !ok;
            ok
        });
        limits.accounts.retain(|account, set| {
            sanitize(set);
            let ok = set.validate_unit(&format!("account '{account}'")).is_ok();
            dropped |= !ok;
            ok
        });
        limits.pools.retain(|pool| {
            let ok = pool.validate().is_ok();
            dropped |= !ok;
            ok
        });
        for pool in &mut limits.pools {
            sanitize(&mut pool.limits);
        }
        limits.queue_wait_ms = limits.queue_wait_ms.min(300_000);
        if dropped {
            let quarantine = path.with_extension(format!("json.corrupt-{}", now_ms()));
            let _ = std::fs::copy(&path, &quarantine);
            tracing::warn!(
                quarantined = %quarantine.display(),
                "quota limits had invalid fields/entries; salvaged valid limits, original quarantined"
            );
        }
        limits
    }

    /// Persist atomically: write a sibling temp file, then rename over the
    /// target, so a crash never leaves a half-written document behind.
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        let path = Self::path_in(data_dir);
        // Unknown/future fields on disk (top level, inside a
        // provider/account limit set or its windows, or inside a
        // pool/member) would be dropped by this typed rewrite;
        // refuse instead, like the sibling stores (GAP6 G2).
        // Load salvage already quarantines a copy of a document
        // with invalid fields but leaves the original in place,
        // so this guard is what stops the next save erasing the
        // unknown fields. Callers persist before applying live
        // (quota admin, onboarding with rollback), so a refusal
        // leaves the file byte-identical and memory unpublished.
        let unknown = crate::unknown_object_fields(&path, |document, report| {
            crate::report_unknown_keys(
                document,
                "",
                &["providerDefaults", "accounts", "pools", "queueWaitMs"],
                &mut *report,
            );
            for section in ["providerDefaults", "accounts"] {
                if let Some(entries) = document.get(section).and_then(|v| v.as_object()) {
                    for entry in entries.values() {
                        if let Some(entry) = entry.as_object() {
                            report_unknown_limit_set_fields(entry, section, &mut *report);
                        }
                    }
                }
            }
            if let Some(pools) = document.get("pools").and_then(|v| v.as_array()) {
                for pool in pools {
                    let Some(pool) = pool.as_object() else { continue };
                    crate::report_unknown_keys(
                        pool,
                        "pools",
                        &["id", "name", "members", "limits", "enabled"],
                        &mut *report,
                    );
                    if let Some(members) = pool.get("members").and_then(|v| v.as_array()) {
                        for member in members {
                            if let Some(member) = member.as_object() {
                                crate::report_unknown_keys(
                                    member,
                                    "pools.members",
                                    &["provider", "connectionId", "connection_id"],
                                    &mut *report,
                                );
                            }
                        }
                    }
                    if let Some(limits) = pool.get("limits").and_then(|v| v.as_object()) {
                        report_unknown_limit_set_fields(limits, "pools.limits", &mut *report);
                    }
                }
            }
        });
        if !unknown.is_empty() {
            return Err(std::io::Error::other(
                crate::unknown_fields_persist_error(FILE_NAME, &unknown),
            ));
        }
        std::fs::create_dir_all(data_dir)?;
        let mut payload = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        payload.push('\n');
        // Unique tmp name: concurrent admin saves sharing one fixed
        // `*.tmp` could rename each other's half-written payload.
        crate::write_secret_file(&path, &payload)
    }

    /// Resolve the budget for a request.
    ///
    /// An account entry **replaces** the provider default wholesale — it is
    /// not merged field-by-field. Rationale: an operator who overrides one
    /// account is describing that account's actual contract with the
    /// provider; inheriting the rest of the provider default would silently
    /// re-impose limits the override exists to escape. An empty `LimitSet` on
    /// an account therefore disables every limit for it, and only an absent
    /// account falls back to `provider_defaults`.
    pub fn resolve(&self, provider: &str, account_key: &str) -> Option<&LimitSet> {
        if !account_key.is_empty() {
            if let Some(set) = self.accounts.get(account_key) {
                return Some(set);
            }
        }
        self.provider_defaults.get(provider)
    }

    /// Enabled pools containing this account, in document order.
    pub fn pools_for(&self, provider: &str, account_key: &str) -> Vec<&QuotaPool> {
        self.pools
            .iter()
            .filter(|pool| pool.contains(provider, account_key))
            .collect()
    }

    /// Validate the whole document's pools + unit metadata (write paths).
    pub fn validate(&self) -> Result<(), String> {
        if self.pools.len() > MAX_POOLS {
            return Err(format!(
                "at most {MAX_POOLS} quota pools allowed, got {}",
                self.pools.len()
            ));
        }
        let mut ids: Vec<&str> = Vec::new();
        for pool in &self.pools {
            pool.validate()?;
            if ids.contains(&pool.id.trim()) {
                return Err(format!("duplicate pool id '{}'", pool.id.trim()));
            }
            ids.push(pool.id.trim());
        }
        for (provider, set) in &self.provider_defaults {
            set.validate_unit(&format!("provider '{provider}'"))?;
        }
        for (account, set) in &self.accounts {
            set.validate_unit(&format!("account '{account}'"))?;
        }
        Ok(())
    }
}

/// State key for a pool's counters. The leading control character keeps
/// pool keys out of the `provider\u{1f}account` namespace entirely.
fn pool_state_key(pool_id: &str) -> String {
    format!("\u{1}pool\u{1f}{pool_id}")
}

// ---------------------------------------------------------------------------
// Verdicts and permits
// ---------------------------------------------------------------------------

/// Token reservation for one request, split into the known prompt and
/// the output side. `output_declared` distinguishes a client-stated
/// `max_tokens` (a real worst case the fit test must honour in full)
/// from the gateway's assumed default when the client stated none:
/// an assumed 4096 must never brick a truthful small quota
/// (tpm=1000 served 2 requests/minute), so assumed output is capped
/// relative to each cap it is judged against, while declared output
/// (including a declared 0) is charged exactly as stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenReserve {
    pub prompt_tokens: u64,
    pub output_tokens: u64,
    pub output_declared: bool,
}

impl TokenReserve {
    pub fn declared(prompt_tokens: u64, output_tokens: u64) -> Self {
        Self {
            prompt_tokens,
            output_tokens,
            output_declared: true,
        }
    }
    pub fn assumed(prompt_tokens: u64, output_tokens: u64) -> Self {
        Self {
            prompt_tokens,
            output_tokens,
            output_declared: false,
        }
    }
    pub fn total(&self) -> u64 {
        self.prompt_tokens.saturating_add(self.output_tokens)
    }
    /// Tokens this reserve counts as against a cap of `cap` tokens:
    /// prompt in full, declared output in full, assumed output at
    /// most a tenth of the cap (at least 1). Settlement reconciles
    /// to actual usage either way.
    pub fn effective_for_cap(&self, cap: u64) -> u64 {
        if self.output_declared {
            return self.total();
        }
        let assumed = self.output_tokens.min((cap / 10).max(1));
        self.prompt_tokens.saturating_add(assumed)
    }
    /// Token cost to attribute a refusal to: prompt plus declared
    /// output only — assumed output is not evidence about the
    /// provider's token ceiling.
    pub fn attribution_tokens(&self) -> u64 {
        if self.output_declared {
            self.total()
        } else {
            self.prompt_tokens
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// A counter is at or over its limit; no request may start yet.
    Exhausted {
        retry_after_ms: u64,
        limit: &'static str,
    },
    /// The in-flight cap is reached; a slot must free up first.
    Busy {
        retry_after_ms: u64,
    },
}

/// A charged request, handed out as `Arc<Permit>`.
///
/// Settle it with [`Permit::release`] so token usage is recorded and the
/// in-flight slot is returned. Settlement is exactly-once across every clone
/// and every exit path: the first `release` wins, later ones are no-ops, and
/// dropping the *last* clone without releasing still returns the slot
/// (settling the admission estimate), so a cancelled request or an aborted
/// stream pump cannot wedge the account. Cloning is how a streaming response
/// keeps the slot for the pump's whole lifetime while the dispatcher that
/// admitted it moves on: the dispatcher's clone dropping settles nothing
/// while the pump's clone lives.
pub struct Permit {
    tracker: QuotaTracker,
    /// One charge per budget set the request was admitted against: the
    /// account's own set plus every pool containing it. Empty = untracked.
    charges: Vec<PermitCharge>,
    released: AtomicBool,
    /// Admission estimate, settled on Drop when no explicit release
    /// happened (aborted pump/task): the upstream may well have
    /// billed, so refunding to zero silently lost the usage.
    reserved_tokens: u64,
}

/// One budget set's slice of a [`Permit`].
struct PermitCharge {
    key: String,
    /// Entry generation at admission. A reset or limit shape change bumps
    /// the generation; a charge stamped with an older one settles as a
    /// no-op rather than decrementing the new generation's in-flight count
    /// or charging its counters.
    generation: u64,
    token_limits: Vec<Limiter>,
    /// Amount reserved against each of `token_limits` at admission
    /// (converted into that limiter's unit), and the bucket each
    /// reservation landed in, so settlement can refund the reservation
    /// from its own bucket before charging actual usage at settle time.
    reserved_amounts: Vec<u64>,
    reserved_buckets: Vec<Option<i64>>,
    counted: bool,
}

impl Permit {
    /// Record token usage and release the in-flight slot. Safe to call
    /// twice, and from any clone: only the first call has any effect.
    pub fn release(&self, tokens_in: u64, tokens_out: u64) {
        let now = now_ms();
        self.release_at(now, tokens_in, tokens_out);
    }

    /// [`Permit::release`] with an injected timestamp.
    pub fn release_at(&self, now_ms: u64, tokens_in: u64, tokens_out: u64) {
        if self.released.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.charges.is_empty() {
            return;
        }
        let total = tokens_in.saturating_add(tokens_out);
        let mut state = self.tracker.lock_state();
        for charge in &self.charges {
            let Some(entry) = state.get_mut(&charge.key) else {
                continue;
            };
            if entry.generation != charge.generation {
                // Reset or shape-changed under this permit: the slots and
                // counters now in the entry belong to a newer generation.
                continue;
            }
            for ((limiter, reserved_bucket), reserved_amount) in charge
                .token_limits
                .iter()
                .zip(&charge.reserved_buckets)
                .zip(&charge.reserved_amounts)
            {
                // Never `ensure` here: recreating a pruned counter or resetting
                // a shape-changed one from a stale permit would resurrect
                // budgets the operator removed. A missing or reshaped counter
                // simply does not take this settlement.
                let Some((_, counter)) = entry
                    .counters
                    .iter_mut()
                    .find(|(name, _)| *name == limiter.name)
                else {
                    continue;
                };
                if counter.shape != Shape::of(limiter) {
                    continue;
                }
                if *reserved_amount > 0 {
                    if let Some(bucket) = reserved_bucket {
                        counter.sub(*bucket, *reserved_amount);
                    }
                }
                let amount = limiter.charge_amount(total);
                if amount > 0 {
                    let bucket = counter.key(now_ms);
                    counter.add(bucket, amount);
                }
            }
            if charge.counted {
                entry.in_flight = entry.in_flight.saturating_sub(1);
            }
        }
        drop(state);
        self.tracker.mark_dirty();
        self.tracker.maybe_save_usage(now_ms, false);
    }

    fn untracked(tracker: QuotaTracker) -> Arc<Permit> {
        Arc::new(Permit {
            tracker,
            charges: Vec::new(),
            released: AtomicBool::new(false),
            reserved_tokens: 0,
        })
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if !self.released.load(Ordering::SeqCst) {
            let now = now_ms();
            self.release_at(now, self.reserved_tokens, 0);
        }
    }
}

const LIMIT_NAMES: [&str; 12] = [
    "rps", "tps", "rpm", "tpm", "rph", "tph", "rpd", "tpd", "rpw", "tpw", "rp_month", "tp_month",
];

#[derive(Serialize, Deserialize)]
struct PersistedUsage {
    saved_at_ms: u64,
    accounts: HashMap<String, PersistedAccount>,
}

#[derive(Serialize, Deserialize)]
struct PersistedAccount {
    generation: u64,
    counters: HashMap<String, PersistedCounter>,
}

#[derive(Serialize, Deserialize)]
struct PersistedCounter {
    window: PersistedWindow,
    basis_ms: u64,
    anchor_ms: u64,
    span: usize,
    month_anchor_day: Option<u32>,
    // Shape identity beyond the window grid. Absent in files written
    // before these fields existed: unit/rate default to the historic
    // tokens meaning and metric is derived from the limit name, so a
    // default-unit counter restores matching its live shape while a
    // converted-unit counter mismatches and resets instead of being
    // reinterpreted in the wrong units.
    #[serde(default)]
    unit: QuotaUnit,
    #[serde(default)]
    rate_bits: u64,
    #[serde(default)]
    requests_metric: Option<bool>,
    buckets: Vec<(i64, u64)>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum PersistedWindow {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
}

impl PersistedWindow {
    fn of(window: Window) -> Self {
        match window {
            Window::Second => Self::Second,
            Window::Minute => Self::Minute,
            Window::Hour => Self::Hour,
            Window::Day => Self::Day,
            Window::Week => Self::Week,
            Window::Month => Self::Month,
        }
    }
    fn to_window(self) -> Window {
        match self {
            Self::Second => Window::Second,
            Self::Minute => Window::Minute,
            Self::Hour => Window::Hour,
            Self::Day => Window::Day,
            Self::Week => Window::Week,
            Self::Month => Window::Month,
        }
    }
}

// ---------------------------------------------------------------------------
// Tracker
// ---------------------------------------------------------------------------

/// Lock order wherever several of these are held at once:
/// `limits` -> `provider_cutoffs` -> `state` -> `persist`.
/// Admission holds the first three across verdict + charge so a
/// limits/cutoff install cannot return while a queued admission
/// still acts on the previous configuration.
struct TrackerInner {
    limits: RwLock<QuotaLimits>,
    /// Serializes limits read-modify-write cycles (pool CRUD, limits
    /// document PUT, free-catalog onboarding): each clones the current
    /// document, edits it, saves and installs it, so two concurrent
    /// editors otherwise lose whichever write lands first.
    limits_update: Mutex<()>,
    /// Operator per-provider quota cutoffs (dashboard quota page),
    /// folded into each account's own set as an rpm cap. Not persisted
    /// here: the source of truth is `quotas.json`, re-folded at boot
    /// and on every override edit.
    provider_cutoffs: RwLock<HashMap<String, u64>>,
    state: Mutex<HashMap<String, AccountState>>,
    persist: Mutex<PersistState>,
    /// Serializes whole saves (snapshot + write). Without it a forced
    /// flush/reset save could run beside an in-flight throttled save:
    /// both wrote the same fixed `*.tmp`, so one could rename the
    /// other's half-written bytes, and the older snapshot could land
    /// last and silently roll counters back.
    save_lock: Mutex<()>,
}

#[derive(Default)]
struct PersistState {
    path: Option<PathBuf>,
    dirty: bool,
    last_save_ms: u64,
}

/// Cloneable handle: clones share the same limits and counters, which is
/// what lets an owned [`Permit`] settle from a spawned stream pump without
/// borrowing the dispatcher's stack.
#[derive(Clone)]
pub struct QuotaTracker {
    inner: Arc<TrackerInner>,
}

impl QuotaTracker {
    pub fn new(limits: QuotaLimits) -> Self {
        Self {
            inner: Arc::new(TrackerInner {
                limits: RwLock::new(limits),
                limits_update: Mutex::new(()),
                provider_cutoffs: RwLock::new(HashMap::new()),
                state: Mutex::new(HashMap::new()),
                persist: Mutex::new(PersistState::default()),
                save_lock: Mutex::new(()),
            }),
        }
    }

    /// Load limits from `$DATA_DIR/quota-limits.json` (missing = no limits)
    /// and restore persisted usage counters from `quota-usage.json`.
    pub fn load(data_dir: &Path) -> Self {
        let tracker = Self::new(QuotaLimits::load(data_dir));
        let path = data_dir.join(USAGE_FILE_NAME);
        tracker.restore_usage(&path, now_ms());
        tracker
            .inner
            .persist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .path = Some(path);
        tracker
    }

    /// Restore counters written by a previous process. Expired buckets
    /// and future-dated buckets beyond one step of clock skew are dropped;
    /// a corrupt file is quarantined and the tracker starts empty
    /// (fail-open: a gateway that starts beats perfect accounting).
    fn restore_usage(&self, path: &Path, now: u64) {
        let Ok(meta) = std::fs::metadata(path) else {
            return;
        };
        if meta.len() > MAX_USAGE_FILE_BYTES {
            tracing::warn!(path = %path.display(), "quota usage file oversized; ignoring");
            return;
        }
        let Ok(text) = crate::read_regular_file_to_string(path) else {
            return;
        };
        let persisted: PersistedUsage = match serde_json::from_str(&text) {
            Ok(p) => p,
            Err(error) => {
                let quarantine = path.with_extension(format!("json.corrupt-{now}"));
                let _ = std::fs::rename(path, &quarantine);
                tracing::warn!(%error, quarantined = %quarantine.display(),
                    "quota usage state corrupt; quarantined, starting empty");
                return;
            }
        };
        let mut state = self.lock_state();
        for (key, account) in persisted.accounts.into_iter().take(MAX_PERSISTED_ACCOUNTS) {
            let mut entry = AccountState {
                generation: account.generation,
                active: true,
                ..Default::default()
            };
            for (name, counter) in account.counters {
                let Some(static_name) = LIMIT_NAMES.iter().find(|n| **n == name) else {
                    continue;
                };
                let window = counter.window.to_window();
                let shape = Shape {
                    window,
                    // basis_ms=0 in a restored non-month file divided by
                    // zero and crash-looped the gateway. Month legitimately
                    // carries basis 0 (calendar buckets), and the shape must
                    // match the live limiter's or the counter is orphaned.
                    basis_ms: if window == Window::Month {
                        0
                    } else {
                        counter.basis_ms.max(1)
                    },
                    anchor_ms: counter.anchor_ms,
                    span: counter.span.clamp(1, 1024),
                    month_anchor_day: counter.month_anchor_day,
                    unit: counter.unit,
                    rate_bits: counter.rate_bits,
                    metric: match counter.requests_metric {
                        Some(true) => Metric::Requests,
                        Some(false) => Metric::Tokens,
                        None if static_name.starts_with('r') => Metric::Requests,
                        None => Metric::Tokens,
                    },
                };
                let probe = Counter::with_ring(shape, Ring::with_len(shape.span));
                let current = probe.key(now);
                let mut ring = Ring::with_len(shape.span);
                for (bucket, used) in counter.buckets {
                    // Keep only buckets still inside the measured window;
                    // allow one future bucket for clock skew, drop rest.
                    if used > 0 && bucket <= current + 1 && bucket > current - shape.span as i64 {
                        ring.add(bucket, used);
                    }
                }
                entry
                    .counters
                    .push((static_name, Counter::with_ring(shape, ring)));
            }
            if !entry.counters.is_empty() {
                state.insert(key, entry);
            }
        }
    }

    pub fn reload(&self, data_dir: &Path) {
        let fresh = Self::load(data_dir);
        let fresh_limits = fresh
            .inner
            .limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let fresh_state = std::mem::take(&mut *fresh.lock_state());
        // Hold the limits write guard across the counter/persist
        // swap: admission takes `limits` first, so it either runs
        // entirely on the old limits+counters or waits and runs
        // entirely on the restored pair — never new limits judged
        // against stale counters with its charge then wiped.
        let mut limits = self.inner.limits.write().unwrap_or_else(|e| e.into_inner());
        *limits = fresh_limits;
        *self.lock_state() = fresh_state;
        let mut persist = self.inner.persist.lock().unwrap_or_else(|e| e.into_inner());
        persist.path = Some(data_dir.join(USAGE_FILE_NAME));
        persist.dirty = false;
    }

    fn mark_dirty(&self) {
        self.inner
            .persist
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dirty = true;
    }

    /// Persist counters if dirty and the throttle elapsed. Called after
    /// mutations with no state lock held; write is atomic tmp+rename.
    /// Saves are serialized on `save_lock`: a forced save waits for an
    /// in-flight one and then snapshots fresh state, while a throttled
    /// (hot-path) save that finds one in flight just leaves `dirty` set
    /// for the next call instead of queueing behind disk IO.
    fn maybe_save_usage(&self, now: u64, force: bool) {
        let _save_guard = if force {
            self.inner
                .save_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        } else {
            match self.inner.save_lock.try_lock() {
                Ok(guard) => guard,
                Err(std::sync::TryLockError::WouldBlock) => return,
                Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            }
        };
        // A restore + reload owns quota-usage.json: skip this save
        // (dirty stays set) instead of landing a pre-restore
        // snapshot over it. Held across snapshot + write, so a
        // saver that started first finishes before the restore
        // handler can acquire the gate and overwrite.
        // Force flush (shutdown / pre-restore snapshot) writes
        // while this thread owns the gate, but must skip while
        // another thread's restore owns the state: blocking then
        // writing would land a pre-restore dirty flag over the
        // reloaded counters. Dirty stays set for the next save.
        if force && crate::server::backup::restore_writer_gate_held_by_other() {
            return;
        }
        let _writer_gate = if force {
            crate::server::backup::restore_writer_gate()
        } else {
            match crate::server::backup::try_restore_writer_gate() {
                Some(guard) => guard,
                None => return,
            }
        };
        let path = {
            let mut persist = self.inner.persist.lock().unwrap_or_else(|e| e.into_inner());
            if !persist.dirty || persist.path.is_none() {
                return;
            }
            if !force && now.saturating_sub(persist.last_save_ms) < SAVE_THROTTLE_MS {
                return;
            }
            persist.dirty = false;
            persist.last_save_ms = now;
            persist.path.clone().unwrap()
        };
        let persisted = {
            let state = self.lock_state();
            PersistedUsage {
                saved_at_ms: now,
                accounts: state
                    .iter()
                    .filter(|(_, e)| e.active && !e.counters.is_empty())
                    .take(MAX_PERSISTED_ACCOUNTS)
                    .map(|(key, entry)| {
                        (
                            key.clone(),
                            PersistedAccount {
                                generation: entry.generation,
                                counters: entry
                                    .counters
                                    .iter()
                                    .map(|(name, counter)| {
                                        (
                                            name.to_string(),
                                            PersistedCounter {
                                                window: PersistedWindow::of(counter.shape.window),
                                                basis_ms: counter.shape.basis_ms,
                                                anchor_ms: counter.shape.anchor_ms,
                                                span: counter.shape.span,
                                                month_anchor_day: counter.shape.month_anchor_day,
                                                unit: counter.shape.unit,
                                                rate_bits: counter.shape.rate_bits,
                                                requests_metric: Some(
                                                    counter.shape.metric == Metric::Requests,
                                                ),
                                                buckets: counter
                                                    .ring
                                                    .buckets
                                                    .iter()
                                                    .filter(|b| b.used > 0)
                                                    .map(|b| (b.key, b.used))
                                                    .collect(),
                                            },
                                        )
                                    })
                                    .collect(),
                            },
                        )
                    })
                    .collect(),
            }
        };
        let Ok(text) = serde_json::to_string(&persisted) else {
            // `dirty` was cleared above; a failed save must not lose the
            // only record that counters still need persisting.
            self.mark_dirty();
            return;
        };
        if crate::write_secret_file(&path, &text).is_err() {
            self.mark_dirty();
        }
    }

    /// Force-persist usage counters now (shutdown / operator action).
    pub fn flush_usage(&self) {
        self.mark_dirty();
        self.maybe_save_usage(now_ms(), true);
    }

    pub fn limits(&self) -> QuotaLimits {
        self.inner
            .limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn set_limits(&self, limits: QuotaLimits) {
        *self.inner.limits.write().unwrap_or_else(|e| e.into_inner()) = limits;
    }

    /// Hold across a limits read-modify-write cycle (clone via
    /// [`Self::limits`], edit, save to disk, [`Self::set_limits`]) so a
    /// concurrent editor cannot be silently overwritten.
    pub fn lock_limits_update(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .limits_update
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Replace the operator cutoff map (provider -> requests/minute
    /// cap per account). A cutoff is the quota page's "window hits"
    /// threshold made real: it folds into the account's existing rpm
    /// limiter (the tighter of the configured rpm and the cutoff), so
    /// admission, the usage verdict and minute-window pacing all read
    /// one mechanism — no second margin. Per the per-window policy a
    /// minute window paces smoothly; hour-and-longer windows are
    /// untouched here and squeeze to their own limits/429s.
    ///
    /// Install is immediate: admission holds a cutoffs read guard
    /// from budget-set resolution through verdict + charge, so this
    /// write either lands before an admission reads its sets (the
    /// admission judges under the new cap) or waits until every
    /// already-queued admission has drained. Once this returns, no
    /// admission can still charge under the previous map.
    pub fn set_provider_cutoffs(&self, cutoffs: HashMap<String, u64>) {
        *self
            .inner
            .provider_cutoffs
            .write()
            .unwrap_or_else(|e| e.into_inner()) =
            cutoffs.into_iter().filter(|(_, cap)| *cap > 0).collect();
    }

    pub fn provider_cutoff(&self, provider: &str) -> Option<u64> {
        self.inner
            .provider_cutoffs
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(provider)
            .copied()
    }

    /// The account's resolved limit set with any operator cutoff
    /// folded in as the rpm cap, or `None` when neither exists.
    /// Pacing/headroom readers use this so they see the same cap
    /// admission enforces.
    pub fn effective_limit_set(&self, provider: &str, account_key: &str) -> Option<LimitSet> {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        let cutoffs = self.lock_cutoffs();
        Self::effective_set(&limits, &cutoffs, provider, account_key)
    }

    /// [`Self::effective_limit_set`] from already-held guards, for
    /// callers that must keep limits+cutoffs pinned across a later
    /// `state` acquisition (admission, `used`).
    fn effective_set(
        limits: &QuotaLimits,
        cutoffs: &HashMap<String, u64>,
        provider: &str,
        account_key: &str,
    ) -> Option<LimitSet> {
        let mut set = limits.resolve(provider, account_key).cloned();
        if let Some(cap) = cutoffs.get(provider).copied() {
            let set = set.get_or_insert_with(LimitSet::default);
            set.rpm = Some(set.rpm.map_or(cap, |rpm| rpm.min(cap)));
        }
        set
    }

    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        self.inner
            .limits
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .save(data_dir)
    }

    /// Every budget set governing this account: its own resolved set
    /// (account override or provider default) plus every enabled pool
    /// containing it. An empty account override disables only its own
    /// set — a pool is a shared ceiling its members cannot override
    /// away; remove the member or disable the pool instead.
    ///
    /// Callers pass the cutoffs map under a read guard they keep
    /// holding through verdict + charge (see
    /// [`Self::set_provider_cutoffs`]); reading the cutoff through a
    /// momentary guard here would let an install return while this
    /// admission is still queued on `state` with the old cap.
    fn budget_sets(
        &self,
        limits: &QuotaLimits,
        cutoffs: &HashMap<String, u64>,
        provider: &str,
        account_key: &str,
    ) -> Vec<(String, Vec<Limiter>)> {
        let mut sets = Vec::new();
        // The operator cutoff folds into the account's own set (never a
        // separate set: pruning to a lone rpm limiter would wipe the
        // account's other counters).
        let own = Self::effective_set(limits, cutoffs, provider, account_key);
        if let Some(set) = &own {
            let limiters = limiters_of(set);
            if !limiters.is_empty() {
                sets.push((state_key(provider, account_key), limiters));
            }
        }
        for pool in limits.pools_for(provider, account_key) {
            let limiters = limiters_of(&pool.limits);
            if !limiters.is_empty() {
                sets.push((pool_state_key(&pool.id), limiters));
            }
        }
        sets
    }

    /// Decide whether a request may start right now.
    ///
    /// When several limits are violated at once the verdict names the one
    /// that resets *last* and `retry_after_ms` is that maximum: waiting only
    /// for the soonest reset would retry into a budget that is still spent.
    /// (Across sibling accounts the soonest reset wins instead — any of them
    /// can serve — but that aggregation is the caller's, not this verdict's.)
    /// Pool budgets verdict exactly like account budgets.
    pub fn check(&self, provider: &str, account_key: &str, now_ms: u64) -> Verdict {
        self.check_with_reserve(
            provider,
            account_key,
            now_ms,
            TokenReserve::declared(0, 0),
        )
    }

    /// [`QuotaTracker::check`] judged with the request's token
    /// reserve, exactly as admission's fit test judges it: a
    /// partly-spent token window that cannot fit this request is
    /// exhausted for this request, however healthy it reads for a
    /// one-token probe. Lane truth with a real reserve and
    /// admission must never disagree on that.
    pub fn check_with_reserve(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
        reserve: TokenReserve,
    ) -> Verdict {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        // Held through the verdict (lock order limits -> cutoffs
        // -> state): a cutoff install cannot return while this
        // check is queued on `state` judging under the old cap.
        let cutoffs = self.lock_cutoffs();
        let sets = self.budget_sets(&limits, &cutoffs, provider, account_key);
        if sets.is_empty() {
            return Verdict::Allowed;
        }
        // Read-only: lane-truth surfaces (ordering, skip reasons,
        // health) call check constantly, including for candidates
        // that will be denied — a check must not create entries,
        // bump generations on shape change, or persist usage.
        // Admission (try_acquire) owns every mutation.
        let state = self.lock_state();
        let mut verdict = Verdict::Allowed;
        for (key, limiters) in &sets {
            verdict = combine_verdicts(
                verdict,
                verdict_for_readonly_reservation(state.get(key), limiters, now_ms, reserve),
            );
        }
        verdict
    }

    /// Charge one request and hand back an owned [`Permit`] that must be
    /// released with the response's token usage. Callers are expected to
    /// have seen [`Verdict::Allowed`] first; `acquire` does not re-check.
    pub fn acquire(&self, provider: &str, account_key: &str, now_ms: u64) -> Arc<Permit> {
        self.acquire_with_reservation(provider, account_key, now_ms, 0)
    }

    /// [`QuotaTracker::acquire`] with `reserved_tokens` charged against every
    /// token limit at admission and reconciled to actual usage on release.
    pub fn acquire_with_reservation(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
        reserved_tokens: u64,
    ) -> Arc<Permit> {
        self.acquire_with_token_reserve(
            provider,
            account_key,
            now_ms,
            TokenReserve::declared(reserved_tokens, 0),
        )
    }

    /// [`QuotaTracker::acquire_with_reservation`] with a split
    /// prompt/output reserve (see [`TokenReserve`]).
    pub fn acquire_with_token_reserve(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
        reserve: TokenReserve,
    ) -> Arc<Permit> {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        // Held through the charge (lock order limits -> cutoffs
        // -> state), same linearization as try_acquire.
        let cutoffs = self.lock_cutoffs();
        let sets = self.budget_sets(&limits, &cutoffs, provider, account_key);
        if sets.is_empty() {
            return Permit::untracked(self.clone());
        }
        let mut state = self.lock_state();
        let charges = self.charge_all(&mut state, sets, now_ms, reserve);
        Arc::new(Permit {
            tracker: self.clone(),
            charges,
            released: AtomicBool::new(false),
            reserved_tokens: reserve.total(),
        })
    }

    /// Check and charge in one step.
    ///
    /// [`QuotaTracker::check`] followed by [`QuotaTracker::acquire`] reads the
    /// counters under one lock and charges under another, so between the two a
    /// concurrent request can take the last slot: the account then runs one over
    /// its budget, and for the RPS/TPS in-flight cap — a hard concurrency wall,
    /// not a soft budget — that is the wrong direction to fail in. This method
    /// keeps the whole decision and the charge under the same `state` guard and
    /// returns the refusal instead of a permit. Account and pool sets are
    /// decided and charged together: a pool refusal charges nothing.
    ///
    /// Lock order is `limits` read -> `provider_cutoffs` read ->
    /// `state`, all held through verdict + charge so a limits or
    /// cutoff install linearizes against queued admissions instead
    /// of returning while they still act on the old configuration.
    /// No guard escapes: the returned [`Permit`] owns a tracker
    /// clone, not a lock.
    pub fn try_acquire(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
    ) -> Result<Arc<Permit>, Verdict> {
        self.try_acquire_with_reservation(provider, account_key, now_ms, 0)
    }

    /// [`QuotaTracker::try_acquire`] with a token reservation.
    ///
    /// The reservation is *charged* at admission so concurrent requests see
    /// it in the token counters and cannot all pass a check none of them has
    /// paid for, and it is a fit test against partly-spent windows:
    /// used + reservation must fit the token budget, so concurrent
    /// streams cannot overshoot the cap by one reserve each. A single
    /// request whose estimate exceeds a whole empty window budget is
    /// still admitted once and then blocks its successors until the
    /// window drains. Settlement refunds the reservation and charges
    /// actual usage, exactly once.
    pub fn try_acquire_with_reservation(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
        reserved_tokens: u64,
    ) -> Result<Arc<Permit>, Verdict> {
        self.try_acquire_with_token_reserve(
            provider,
            account_key,
            now_ms,
            TokenReserve::declared(reserved_tokens, 0),
        )
    }

    /// [`QuotaTracker::try_acquire_with_reservation`] with a split
    /// prompt/output reserve (see [`TokenReserve`]): the fit test and
    /// the admission charge both use the per-cap effective reserve,
    /// so an assumed output cannot brick a small token cap while a
    /// declared `max_tokens` still fits exactly.
    pub fn try_acquire_with_token_reserve(
        &self,
        provider: &str,
        account_key: &str,
        now_ms: u64,
        reserve: TokenReserve,
    ) -> Result<Arc<Permit>, Verdict> {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        // Held through verdict + charge: see the lock-order note
        // on try_acquire. Dropping this guard after budget_sets
        // would let set_provider_cutoffs return while this
        // admission is queued on `state` under the old cap.
        let cutoffs = self.lock_cutoffs();
        let sets = self.budget_sets(&limits, &cutoffs, provider, account_key);
        if sets.is_empty() {
            return Ok(Permit::untracked(self.clone()));
        }
        let mut state = self.lock_state();
        let mut verdict = Verdict::Allowed;
        for (key, limiters) in &sets {
            let entry = state.entry(key.clone()).or_default();
            entry.active = true;
            entry.prune_to(limiters);
            for limiter in limiters {
                entry.ensure(limiter);
            }
            verdict = combine_verdicts(
                verdict,
                verdict_for_reservation(entry, limiters, now_ms, reserve),
            );
        }
        if verdict != Verdict::Allowed {
            return Err(verdict);
        }
        // Charged with the same guard that decided: no other request can slip
        // into the slot this call just admitted to.
        let charges = self.charge_all(&mut state, sets, now_ms, reserve);
        Ok(Arc::new(Permit {
            tracker: self.clone(),
            charges,
            released: AtomicBool::new(false),
            reserved_tokens: reserve.total(),
        }))
    }

    /// Charge every budget set for an admitted request: request counters,
    /// the token reservation (converted per limiter unit) and in-flight
    /// slots, stamping each charge with its entry's current generation
    /// (after any prune/shape-change bump above).
    fn charge_all(
        &self,
        state: &mut HashMap<String, AccountState>,
        sets: Vec<(String, Vec<Limiter>)>,
        now_ms: u64,
        reserve: TokenReserve,
    ) -> Vec<PermitCharge> {
        let mut charges = Vec::with_capacity(sets.len());
        for (key, limiters) in sets {
            let entry = state.entry(key.clone()).or_default();
            entry.active = true;
            entry.prune_to(&limiters);
            let capped = is_capped(&limiters);
            let mut token_limits = Vec::new();
            let mut reserved_amounts = Vec::new();
            let mut reserved_buckets = Vec::new();
            for limiter in &limiters {
                let index = entry.ensure(limiter);
                let counter = &mut entry.counters[index].1;
                let bucket = counter.key(now_ms);
                match limiter.metric {
                    Metric::Requests => counter.add(bucket, 1),
                    Metric::Tokens => {
                        let amount = limiter.charge_reserve_amount(&reserve);
                        if amount > 0 {
                            counter.add(bucket, amount);
                            reserved_buckets.push(Some(bucket));
                        } else {
                            reserved_buckets.push(None);
                        }
                        reserved_amounts.push(amount);
                        token_limits.push(limiter.clone());
                    }
                }
            }
            if capped {
                entry.in_flight = entry.in_flight.saturating_add(1);
            }
            charges.push(PermitCharge {
                key,
                generation: entry.generation,
                token_limits,
                reserved_amounts,
                reserved_buckets,
                counted: capped,
            });
        }
        self.mark_dirty();
        charges
    }

    /// Requests currently in flight for an account (0 when untracked).
    pub fn in_flight(&self, provider: &str, account_key: &str) -> u64 {
        self.lock_state()
            .get(&state_key(provider, account_key))
            .map(|s| s.in_flight)
            .unwrap_or(0)
    }

    /// Remaining-budget fraction (0..=1) across every pool containing
    /// this account: the minimum `1 - used/limit` over pool limiters,
    /// or `None` when no pool governs it. Selection takes the min of
    /// this and its learned/user-limit headroom, so a nearly-spent
    /// shared pool steers traffic to siblings outside it.
    pub fn pool_headroom(&self, provider: &str, account_key: &str, now_ms: u64) -> Option<f64> {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        let pools = limits.pools_for(provider, account_key);
        if pools.is_empty() {
            return None;
        }
        let mut state = self.lock_state();
        let mut headroom: Option<f64> = None;
        for pool in pools {
            let limiters = limiters_of(&pool.limits);
            if limiters.is_empty() {
                continue;
            }
            let entry = state.entry(pool_state_key(&pool.id)).or_default();
            entry.active = true;
            entry.prune_to(&limiters);
            for limiter in &limiters {
                let index = entry.ensure(limiter);
                let used = entry.counters[index].1.used(now_ms);
                let fraction = if limiter.limit == 0 {
                    0.0
                } else {
                    1.0 - (used as f64 / limiter.limit as f64)
                }
                .clamp(0.0, 1.0);
                headroom = Some(headroom.map_or(fraction, |known: f64| known.min(fraction)));
            }
        }
        headroom
    }

    /// Usage recorded against one pool limit right now, in the limit's
    /// display unit (milli-units divided back out), or `None` when the
    /// pool or limit is not configured. Observability only.
    pub fn pool_used(&self, pool_id: &str, limit_name: &'static str, now_ms: u64) -> Option<f64> {
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        let pool = limits.pools.iter().find(|pool| pool.id == pool_id)?;
        let limiters = limiters_of(&pool.limits);
        let limiter = limiters.iter().find(|l| l.name == limit_name)?;
        let mut state = self.lock_state();
        let entry = state.entry(pool_state_key(pool_id)).or_default();
        entry.active = true;
        entry.prune_to(&limiters);
        let index = entry.ensure(limiter);
        Some(limiter.display_used(entry.counters[index].1.used(now_ms)))
    }

    /// Drop recorded usage without touching the configuration.
    ///
    /// The operator escape hatch behind `POST /v1/quota/reset`: an account
    /// stuck behind a spent budget (or a counter that outlived a bug) can be
    /// zeroed without editing the limits file or restarting the gateway. Every
    /// counter the account had is discarded, so the next check starts from an
    /// empty budget. Returns how many entries were cleared. Resetting an
    /// account also clears every pool containing it (the shared counters
    /// are that account's spend too); resetting a provider clears its
    /// accounts and any pool with a member of that provider; resetting
    /// everything clears pools as well.
    ///
    /// The entry itself stays as a tombstone with a bumped generation: a
    /// request still in flight from before the reset holds a permit stamped
    /// with the old generation, and its settlement must not decrement the
    /// fresh in-flight count or charge the fresh counters.
    pub fn reset(&self, provider: Option<&str>, account_key: Option<&str>) -> usize {
        let pool_keys: Vec<String> = {
            let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
            limits
                .pools
                .iter()
                .filter(|pool| match (provider, account_key) {
                    (None, _) => true,
                    (Some(provider), Some(account_key)) => {
                        pool.contains(provider, account_key)
                            || pool.members.iter().any(|member| {
                                member.connection_id == account_key
                                    && member.provider.as_deref() == Some(provider)
                            })
                    }
                    (Some(provider), None) => pool
                        .members
                        .iter()
                        .any(|member| member.provider.as_deref() == Some(provider)),
                })
                .map(|pool| pool_state_key(&pool.id))
                .collect()
        };
        let mut state = self.lock_state();
        let mut cleared = 0;
        for (key, entry) in state.iter_mut() {
            let matches = pool_keys.contains(key)
                || match provider {
                    None => true,
                    Some(provider) => match account_key {
                        Some(account_key) => key == &state_key(provider, account_key),
                        None => key.starts_with(&format!("{provider}\u{1f}")),
                    },
                };
            if !matches {
                continue;
            }
            if entry.active {
                cleared += 1;
            }
            entry.counters.clear();
            entry.in_flight = 0;
            entry.generation = entry.generation.wrapping_add(1);
            entry.active = false;
        }
        drop(state);
        self.mark_dirty();
        self.maybe_save_usage(now_ms(), true);
        cleared
    }

    /// Clear one pool's counters by id. `false` when no such pool/entry.
    pub fn reset_pool(&self, pool_id: &str) -> bool {
        let mut state = self.lock_state();
        let cleared = match state.get_mut(&pool_state_key(pool_id)) {
            Some(entry) if entry.active => {
                entry.counters.clear();
                entry.in_flight = 0;
                entry.generation = entry.generation.wrapping_add(1);
                entry.active = false;
                true
            }
            _ => false,
        };
        drop(state);
        if cleared {
            self.mark_dirty();
            self.maybe_save_usage(now_ms(), true);
        }
        cleared
    }

    /// Usage recorded against one limit right now, or `None` when that limit
    /// is not configured for the account. Observability and tests only.
    /// Converted-unit counters report their internal milli-unit count;
    /// use [`QuotaTracker::pool_used`] for display units.
    pub fn used(
        &self,
        provider: &str,
        account_key: &str,
        limit_name: &'static str,
        now_ms: u64,
    ) -> Option<u64> {
        // Guards held through `state`: this reader prunes counters
        // to the snapshot's limiters, so a cutoff/limits install
        // landing between snapshot and state lock could have its
        // fresh counter pruned away by the stale snapshot.
        let limits = self.inner.limits.read().unwrap_or_else(|e| e.into_inner());
        let cutoffs = self.lock_cutoffs();
        let set = Self::effective_set(&limits, &cutoffs, provider, account_key)?;
        let limiters = limiters_of(&set);
        let limiter = limiters.iter().find(|l| l.name == limit_name)?;
        let mut state = self.lock_state();
        let entry = state.entry(state_key(provider, account_key)).or_default();
        entry.active = true;
        entry.prune_to(&limiters);
        let index = entry.ensure(limiter);
        Some(entry.counters[index].1.used(now_ms))
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, HashMap<String, AccountState>> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_cutoffs(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, u64>> {
        self.inner
            .provider_cutoffs
            .read()
            .unwrap_or_else(|e| e.into_inner())
    }
}

/// Worst of two verdicts: exhaustion outranks busy, and within a kind
/// the longest wait wins (waiting less retries into a spent budget).
fn combine_verdicts(a: Verdict, b: Verdict) -> Verdict {
    use Verdict::*;
    match (a, b) {
        (Allowed, other) => other,
        (other, Allowed) => other,
        (
            Exhausted {
                retry_after_ms: ra,
                limit: la,
            },
            Exhausted {
                retry_after_ms: rb,
                limit: lb,
            },
        ) => {
            if rb > ra {
                Exhausted {
                    retry_after_ms: rb,
                    limit: lb,
                }
            } else {
                Exhausted {
                    retry_after_ms: ra,
                    limit: la,
                }
            }
        }
        (
            Exhausted {
                retry_after_ms,
                limit,
            },
            Busy {
                retry_after_ms: busy,
            },
        )
        | (
            Busy {
                retry_after_ms: busy,
            },
            Exhausted {
                retry_after_ms,
                limit,
            },
        ) => Exhausted {
            retry_after_ms: retry_after_ms.max(busy),
            limit,
        },
        (Busy { retry_after_ms: ra }, Busy { retry_after_ms: rb }) => Busy {
            retry_after_ms: ra.max(rb),
        },
    }
}

/// The verdict for one account: the maximum `retry_after_ms` across every
/// violated limit (the in-flight cap included), naming the limit that
/// resets last. Exhaustion outranks busy — queueing for a slot cannot help
/// while a budget is spent — but the wait still covers the busy slot.
/// [`verdict_for`] without touching the entry: a missing entry or
/// counter reads as fresh (admission would create/reset it), and a
/// shape-changed counter reads as the reset admission would apply.
fn verdict_for_readonly(
    entry: Option<&AccountState>,
    limiters: &[Limiter],
    now_ms: u64,
) -> Verdict {
    let mut worst: Option<(u64, &'static str)> = None;
    for limiter in limiters {
        let counter = entry.and_then(|entry| {
            entry
                .counters
                .iter()
                .find(|(name, counter)| {
                    *name == limiter.name && counter.shape == Shape::of(limiter)
                })
                .map(|(_, counter)| counter)
        });
        let used = counter.map(|counter| counter.used_readonly(now_ms)).unwrap_or(0);
        if used >= limiter.limit {
            let retry_after_ms = counter
                .map(|counter| counter.retry_after_readonly(limiter, now_ms))
                .unwrap_or_else(|| next_second_boundary(now_ms));
            if worst.is_none_or(|(known, _)| retry_after_ms > known) {
                worst = Some((retry_after_ms, limiter.name));
            }
        }
    }
    let busy = is_capped(limiters)
        && entry.is_some_and(|entry| entry.in_flight >= IN_FLIGHT_CAP);
    match (worst, busy) {
        (Some((retry_after_ms, limit)), true) => Verdict::Exhausted {
            retry_after_ms: retry_after_ms.max(next_second_boundary(now_ms)),
            limit,
        },
        (Some((retry_after_ms, limit)), false) => Verdict::Exhausted {
            retry_after_ms,
            limit,
        },
        (None, true) => Verdict::Busy {
            retry_after_ms: next_second_boundary(now_ms),
        },
        (None, false) => Verdict::Allowed,
    }
}

/// [`verdict_for_readonly`] plus admission's reservation fit test,
/// mutating nothing: the same empty-window oversize admission, the
/// same below-threshold retry instant.
fn verdict_for_readonly_reservation(
    entry: Option<&AccountState>,
    limiters: &[Limiter],
    now_ms: u64,
    reserve: TokenReserve,
) -> Verdict {
    let verdict = verdict_for_readonly(entry, limiters, now_ms);
    if verdict != Verdict::Allowed || reserve.total() == 0 {
        return verdict;
    }
    let mut worst: Option<(u64, &'static str)> = None;
    for limiter in limiters
        .iter()
        .filter(|l| l.metric == Metric::Tokens && l.unit != QuotaUnit::Requests)
    {
        let Some(counter) = entry.and_then(|entry| {
            entry
                .counters
                .iter()
                .find(|(name, counter)| {
                    *name == limiter.name && counter.shape == Shape::of(limiter)
                })
                .map(|(_, counter)| counter)
        }) else {
            continue;
        };
        let used = counter.used_readonly(now_ms);
        let charge = limiter.fit_amount(&reserve);
        if used > 0 && charge > 0 && used.saturating_add(charge) > limiter.limit {
            let threshold = limiter.limit.saturating_sub(charge).saturating_add(1);
            let retry_after_ms = counter.retry_after_readonly_below(limiter, now_ms, threshold);
            if worst.is_none_or(|(known, _)| retry_after_ms > known) {
                worst = Some((retry_after_ms, limiter.name));
            }
        }
    }
    match worst {
        Some((retry_after_ms, limit)) => Verdict::Exhausted {
            retry_after_ms,
            limit,
        },
        None => Verdict::Allowed,
    }
}

fn verdict_for(entry: &mut AccountState, limiters: &[Limiter], now_ms: u64) -> Verdict {
    let mut worst: Option<(u64, &'static str)> = None;
    for limiter in limiters {
        let Some((_, counter)) = entry.counters.iter_mut().find(|(n, _)| *n == limiter.name) else {
            continue;
        };
        if counter.used(now_ms) >= limiter.limit {
            let retry_after_ms = counter.retry_after(limiter, now_ms);
            if worst.is_none_or(|(known, _)| retry_after_ms > known) {
                worst = Some((retry_after_ms, limiter.name));
            }
        }
    }
    let busy = is_capped(limiters) && entry.in_flight >= IN_FLIGHT_CAP;
    match (worst, busy) {
        (Some((retry_after_ms, limit)), true) => Verdict::Exhausted {
            retry_after_ms: retry_after_ms.max(next_second_boundary(now_ms)),
            limit,
        },
        (Some((retry_after_ms, limit)), false) => Verdict::Exhausted {
            retry_after_ms,
            limit,
        },
        (None, true) => Verdict::Busy {
            retry_after_ms: next_second_boundary(now_ms),
        },
        (None, false) => Verdict::Allowed,
    }
}

/// [`verdict_for`] plus the reservation fit test for token windows.
fn verdict_for_reservation(
    entry: &mut AccountState,
    limiters: &[Limiter],
    now_ms: u64,
    reserve: TokenReserve,
) -> Verdict {
    let verdict = verdict_for(entry, limiters, now_ms);
    if verdict != Verdict::Allowed || reserve.total() == 0 {
        return verdict;
    }
    let mut worst: Option<(u64, &'static str)> = None;
    // Requests-unit token-side budgets count requests, not tokens:
    // the reservation there is one request, already judged by
    // verdict_for's used>=limit.
    for limiter in limiters
        .iter()
        .filter(|l| l.metric == Metric::Tokens && l.unit != QuotaUnit::Requests)
    {
        let Some((_, counter)) = entry.counters.iter_mut().find(|(n, _)| *n == limiter.name) else {
            continue;
        };
        let used = counter.used(now_ms);
        let charge = limiter.fit_amount(&reserve);
        // Empty window: admit one oversize request rather than
        // deadlocking a budget smaller than a single estimate.
        if used > 0 && charge > 0 && used.saturating_add(charge) > limiter.limit {
            // Wait until usage falls far enough for THIS reserve to
            // fit, not merely below the limit: retry_after alone
            // assumed used >= limit and answered ~1s for a fit
            // denial on a 60s window, looping clients into the wall.
            let threshold = limiter.limit.saturating_sub(charge).saturating_add(1);
            let retry_after_ms = counter.retry_after_below(limiter, now_ms, threshold);
            if worst.is_none_or(|(known, _)| retry_after_ms > known) {
                worst = Some((retry_after_ms, limiter.name));
            }
        }
    }
    match worst {
        Some((retry_after_ms, limit)) => Verdict::Exhausted {
            retry_after_ms,
            limit,
        },
        None => Verdict::Allowed,
    }
}

/// A request can only run alone while an RPS or TPS budget exists; otherwise
/// concurrency is left to the caller (`max_in_flight` is unlimited).
const IN_FLIGHT_CAP: u64 = 1;

fn is_capped(limiters: &[Limiter]) -> bool {
    limiters.iter().any(|l| l.window == Window::Second)
}

fn next_second_boundary(now_ms: u64) -> u64 {
    (1_000 - now_ms % 1_000).max(1)
}

fn state_key(provider: &str, account_key: &str) -> String {
    format!("{provider}\u{1f}{account_key}")
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metric {
    Requests,
    Tokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Window {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
}

impl Window {
    /// Full window width; the monthly window is handled by calendar math.
    fn width_ms(self) -> u64 {
        match self {
            Window::Second => 1_000,
            Window::Minute => 60_000,
            Window::Hour => 3_600_000,
            Window::Day => 86_400_000,
            Window::Week => 604_800_000,
            Window::Month => 0,
        }
    }
}

/// One configured limit, resolved from a [`LimitSet`] on every call so a
/// config change takes effect without restarting the tracker.
#[derive(Clone, Debug)]
struct Limiter {
    name: &'static str,
    /// Effective ceiling in counter units (milli-units for converted
    /// neuron/usd token-side limits).
    limit: u64,
    metric: Metric,
    /// Unit of the owning set; only token-side limiters convert.
    unit: QuotaUnit,
    units_per_1k_tokens: f64,
    window: Window,
    fixed: bool,
    month_anchor_day: Option<u32>,
    /// Bucket width used for the counter key.
    basis_ms: u64,
    /// Offset of the bucket grid from the epoch.
    anchor_ms: u64,
    /// How many buckets make up the measured window.
    span: usize,
}

impl Limiter {
    /// Counter amount for `tokens` settled/reserved tokens under this
    /// limiter's unit. Converted units ceil to the next milli-unit so a
    /// fractional charge is never rounded down to free.
    fn charge_amount(&self, tokens: u64) -> u64 {
        if tokens == 0 {
            return 0;
        }
        match self.unit {
            QuotaUnit::Tokens | QuotaUnit::Requests => tokens,
            QuotaUnit::Neurons | QuotaUnit::Usd => {
                // milli-units: tokens/1000 * rate * 1000 = tokens * rate
                let amount = (tokens as f64 * self.units_per_1k_tokens).ceil();
                if amount.is_finite() && amount > 0.0 {
                    amount.min(u64::MAX as f64) as u64
                } else {
                    0
                }
            }
        }
    }

    /// Admission charge for a split reserve in this limiter's counter
    /// units: declared output in full; assumed output capped at a
    /// tenth of this limit (plus the prompt charge), so a default
    /// reserve cannot brick a small cap. Converted units cap in
    /// counter units, which is the same fraction of the budget.
    /// Fit-test amount: assumed output capped so a small quota is
    /// not bricked by the gateway's own guess.
    fn fit_amount(&self, reserve: &TokenReserve) -> u64 {
        if reserve.output_declared {
            return self.charge_amount(reserve.total());
        }
        let prompt_charge = self.charge_amount(reserve.prompt_tokens);
        let assumed_cap = prompt_charge.saturating_add((self.limit / 10).max(1));
        self.charge_amount(reserve.total()).min(assumed_cap)
    }

    /// Admission charge: prompt + full assumed output. Charging only
    /// the capped fit amount let N concurrent requests each settle
    /// far above what admission saw (TPM overshoot by herd).
    /// Settlement refunds this and records actual usage exactly once,
    /// so sequential traffic on a small quota is unaffected.
    fn charge_reserve_amount(&self, reserve: &TokenReserve) -> u64 {
        self.charge_amount(reserve.total())
    }

    /// Counter value back in display units (whole neurons/dollars).
    fn display_used(&self, used: u64) -> f64 {
        if self.metric == Metric::Tokens && self.unit.milli_scaled() {
            used as f64 / 1000.0
        } else {
            used as f64
        }
    }
}

fn limiters_of(set: &LimitSet) -> Vec<Limiter> {
    let windows = set.windows;
    let mut out = Vec::with_capacity(12);
    let mut push = |name: &'static str,
                    window: Window,
                    metric: Metric,
                    value: Option<u64>,
                    mode: WindowMode| {
        let Some(limit) = value else { return };
        let (fixed, basis_ms, anchor_ms, span, month_anchor_day) = match (window, mode) {
            (Window::Month, WindowMode::Rolling) => (false, 0, 0, 1, None),
            (Window::Month, WindowMode::Fixed { anchor_minute, .. }) => {
                (true, 0, 0, 1, Some(anchor_minute.clamp(1, 28)))
            }
            // The weekly window is the only size that carries a weekday: the
            // grid starts on the chosen weekday at the chosen time, so
            // "resets Monday 09:00" lands on Monday 09:00 and not on whatever
            // weekday the epoch happened to be.
            (
                Window::Week,
                WindowMode::Fixed {
                    anchor_minute,
                    anchor_weekday: Some(weekday),
                },
            ) => (
                true,
                window.width_ms(),
                weekday_anchor_ms(weekday % 7, u64::from(anchor_minute % 1_440) * 60_000),
                1,
                None,
            ),
            (window, WindowMode::Fixed { anchor_minute, .. }) => (
                true,
                window.width_ms(),
                u64::from(anchor_minute % 1_440) * 60_000,
                1,
                None,
            ),
            (window, WindowMode::Rolling) => {
                // `span` is one bucket past the window width: an entry in
                // bucket `k` is counted until bucket `k + span` starts, so
                // it is never forgotten before its window has fully elapsed
                // (the old exact-span rings forgot an entry up to one bucket
                // width early — a whole day for the weekly limit). The price
                // is lingering less than one bucket width past the window,
                // which the fine basis keeps small.
                let (basis_ms, span) = match window {
                    Window::Second => (10, 101),
                    Window::Minute => (100, 601),
                    Window::Hour => (10_000, 361),
                    Window::Day => (600_000, 145),
                    Window::Week => (3_600_000, 169),
                    Window::Month => unreachable!("monthly handled above"),
                };
                (false, basis_ms, 0, span, None)
            }
        };
        // Unit semantics: `requests` makes token-side budgets count
        // requests (charged once at admission, never at settlement);
        // converted units scale the ceiling into milli-units.
        let (metric, limit) = match (metric, set.unit) {
            (Metric::Tokens, QuotaUnit::Requests) => (Metric::Requests, limit),
            (Metric::Tokens, unit) if unit.milli_scaled() => (metric, limit.saturating_mul(1000)),
            _ => (metric, limit),
        };
        out.push(Limiter {
            name,
            limit,
            metric,
            unit: set.unit,
            units_per_1k_tokens: set.units_per_1k_tokens.unwrap_or(0.0),
            window,
            fixed,
            month_anchor_day,
            basis_ms,
            anchor_ms,
            span,
        });
    };

    push(
        "rps",
        Window::Second,
        Metric::Requests,
        set.rps,
        windows.rps,
    );
    push("tps", Window::Second, Metric::Tokens, set.tps, windows.tps);
    push(
        "rpm",
        Window::Minute,
        Metric::Requests,
        set.rpm,
        windows.rpm,
    );
    push("tpm", Window::Minute, Metric::Tokens, set.tpm, windows.tpm);
    push("rph", Window::Hour, Metric::Requests, set.rph, windows.rph);
    push("tph", Window::Hour, Metric::Tokens, set.tph, windows.tph);
    push("rpd", Window::Day, Metric::Requests, set.rpd, windows.rpd);
    push("tpd", Window::Day, Metric::Tokens, set.tpd, windows.tpd);
    push("rpw", Window::Week, Metric::Requests, set.rpw, windows.rpw);
    push("tpw", Window::Week, Metric::Tokens, set.tpw, windows.tpw);
    push(
        "rp_month",
        Window::Month,
        Metric::Requests,
        set.rp_month,
        windows.rp_month,
    );
    push(
        "tp_month",
        Window::Month,
        Metric::Tokens,
        set.tp_month,
        windows.tp_month,
    );
    out
}

#[derive(Clone, Copy, Default, Debug)]
struct Bucket {
    key: i64,
    used: u64,
}

/// Fixed-capacity bucket ring. Capacity is chosen from the limit's window, so
/// memory per configured limit is constant and an account costs a few KiB no
/// matter how much traffic it sees — the bounded-counter requirement.
#[derive(Clone, Debug)]
struct Ring {
    buckets: Vec<Bucket>,
}

impl Ring {
    fn with_len(len: usize) -> Self {
        Self {
            buckets: vec![Bucket::default(); len],
        }
    }

    fn len(&self) -> usize {
        self.buckets.len()
    }

    /// Usage recorded in bucket `key`; 0 when the slot holds another era.
    fn get(&self, key: i64) -> u64 {
        let slot = &self.buckets[key.rem_euclid(self.len() as i64) as usize];
        if slot.key == key {
            slot.used
        } else {
            0
        }
    }

    fn add(&mut self, key: i64, amount: u64) {
        let index = key.rem_euclid(self.len() as i64) as usize;
        if self.buckets[index].key != key {
            self.buckets[index] = Bucket { key, used: 0 };
        }
        self.buckets[index].used = self.buckets[index].used.saturating_add(amount);
    }
}

/// Shape of a counter; when the resolved limiter no longer matches, the
/// counter is reset (a window-mode change invalidates old bucket keys).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    window: Window,
    basis_ms: u64,
    anchor_ms: u64,
    span: usize,
    month_anchor_day: Option<u32>,
    /// Unit/rate are part of the counter's meaning: changing them
    /// must reset, not reinterpret old charges in new units.
    unit: QuotaUnit,
    rate_bits: u64,
    metric: Metric,
}

impl Shape {
    fn of(limiter: &Limiter) -> Self {
        Self {
            window: limiter.window,
            basis_ms: limiter.basis_ms,
            anchor_ms: limiter.anchor_ms,
            span: limiter.span,
            month_anchor_day: limiter.month_anchor_day,
            unit: limiter.unit,
            rate_bits: limiter.units_per_1k_tokens.to_bits(),
            metric: limiter.metric,
        }
    }
}

#[derive(Clone, Debug)]
struct Counter {
    shape: Shape,
    ring: Ring,
    /// Running sum of the buckets inside the window ending at `total_key`.
    /// `used` used to re-sum the whole ring on every check — up to 601
    /// buckets for the minute window, times 12 limits, under the global
    /// state lock (~11.5us per check with all limits configured). The
    /// total is maintained incrementally on add/sub and rolled forward by
    /// expiring/entering buckets as time advances; a large jump (or time
    /// moving backwards) recomputes from the ring, which stays the
    /// source of truth for persistence and retry-after walks.
    total: u64,
    total_key: Option<i64>,
}

impl Counter {
    fn new(limiter: &Limiter) -> Self {
        Self::with_ring(Shape::of(limiter), Ring::with_len(limiter.span))
    }

    fn with_ring(shape: Shape, ring: Ring) -> Self {
        Self {
            shape,
            ring,
            total: 0,
            total_key: None,
        }
    }

    fn key(&self, now_ms: u64) -> i64 {
        if self.shape.window == Window::Month {
            month_key(now_ms, self.shape.month_anchor_day)
        } else {
            bucket_key(now_ms, self.shape.basis_ms, self.shape.anchor_ms)
        }
    }

    /// Is `key` inside the window the running total currently covers?
    fn in_total_window(&self, key: i64) -> bool {
        self.total_key
            .is_some_and(|total_key| key > total_key - self.shape.span as i64 && key <= total_key)
    }

    fn add(&mut self, key: i64, amount: u64) {
        let index = key.rem_euclid(self.ring.len() as i64) as usize;
        let key_in_window = self.in_total_window(key);
        let (total_key, span) = (self.total_key, self.shape.span as i64);
        let slot = &mut self.ring.buckets[index];
        if slot.key != key {
            // The slot's previous era is discarded; if the running total
            // still counted it, it stops counting now.
            let slot_in_window = total_key
                .is_some_and(|total_key| slot.key > total_key - span && slot.key <= total_key);
            let discarded = if slot_in_window { slot.used } else { 0 };
            *slot = Bucket { key, used: 0 };
            self.total = self.total.saturating_sub(discarded);
        }
        slot.used = slot.used.saturating_add(amount);
        if key_in_window {
            self.total = self.total.saturating_add(amount);
        }
    }

    fn sub(&mut self, key: i64, amount: u64) {
        let index = key.rem_euclid(self.ring.len() as i64) as usize;
        let key_in_window = self.in_total_window(key);
        let slot = &mut self.ring.buckets[index];
        if slot.key == key {
            let actual = amount.min(slot.used);
            slot.used -= actual;
            if key_in_window {
                self.total = self.total.saturating_sub(actual);
            }
        }
    }

    fn used(&mut self, now_ms: u64) -> u64 {
        let key = self.key(now_ms);
        self.advance_total(key);
        self.total
    }

    /// [`Counter::used`] from the ring alone, mutating nothing.
    fn used_readonly(&self, now_ms: u64) -> u64 {
        let key = self.key(now_ms);
        let span = self.shape.span as i64;
        self.ring
            .buckets
            .iter()
            .filter(|bucket| bucket.key > key - span && bucket.key <= key)
            .map(|bucket| bucket.used)
            .fold(0u64, u64::saturating_add)
    }

    /// [`Counter::retry_after`] mutating nothing.
    fn retry_after_readonly(&self, limiter: &Limiter, now_ms: u64) -> u64 {
        self.retry_after_readonly_below(limiter, now_ms, limiter.limit)
    }

    /// [`Counter::retry_after_below`] mutating nothing.
    fn retry_after_readonly_below(
        &self,
        limiter: &Limiter,
        now_ms: u64,
        threshold: u64,
    ) -> u64 {
        if self.shape.window == Window::Month {
            return month_retry_after(self.shape.month_anchor_day, now_ms);
        }
        let key = self.key(now_ms);
        if limiter.fixed {
            return bucket_end(key, self.shape.basis_ms, self.shape.anchor_ms)
                .saturating_sub(now_ms)
                .max(1)
                .min(limiter.window.width_ms());
        }
        let mut remaining = self.used_readonly(now_ms);
        for offset in (0..self.shape.span as i64).rev() {
            remaining = remaining.saturating_sub(self.ring.get(key - offset));
            if remaining < threshold {
                return rolling_exit_ms(
                    key - offset,
                    self.shape.span,
                    self.shape.basis_ms,
                    self.shape.anchor_ms,
                )
                .saturating_sub(now_ms)
                .max(1)
                .min(limiter.window.width_ms());
            }
        }
        rolling_exit_ms(
            key,
            self.shape.span,
            self.shape.basis_ms,
            self.shape.anchor_ms,
        )
        .saturating_sub(now_ms)
        .max(1)
        .min(limiter.window.width_ms())
    }

    /// Roll the running total forward to the window ending at `key`.
    fn advance_total(&mut self, key: i64) {
        let span = self.shape.span as i64;
        match self.total_key {
            Some(total_key) if total_key == key => {}
            Some(total_key) if key > total_key && (key - total_key) * 2 <= span => {
                // Expire buckets that left the window, admit buckets that
                // entered it (future-dated buckets charged early, e.g. a
                // settlement after clock skew). Expiry first: an entering
                // bucket shares its slot with the expiring one span below.
                for expired in (total_key - span + 1)..=(key - span) {
                    self.total = self.total.saturating_sub(self.ring.get(expired));
                }
                for entered in (total_key + 1)..=key {
                    self.total = self.total.saturating_add(self.ring.get(entered));
                }
                self.total_key = Some(key);
            }
            _ => {
                // First use, a jump too large to roll, or time moved
                // backwards: recompute from the ring.
                self.total = self
                    .ring
                    .buckets
                    .iter()
                    .filter(|bucket| bucket.key > key - span && bucket.key <= key)
                    .map(|bucket| bucket.used)
                    .fold(0u64, u64::saturating_add);
                self.total_key = Some(key);
            }
        }
    }

    /// Milliseconds until the counter would fall below `limit`, assuming no
    /// further usage. Advisory: callers sleep this long and re-check.
    fn retry_after(&mut self, limiter: &Limiter, now_ms: u64) -> u64 {
        self.retry_after_below(limiter, now_ms, limiter.limit)
    }

    /// Milliseconds until usage falls below `threshold`. The fit
    /// test needs a lower threshold than the limit itself (room for
    /// the incoming reserve), and asking only for below-limit on a
    /// partly-spent window answered the oldest bucket's exit — ~now.
    fn retry_after_below(&mut self, limiter: &Limiter, now_ms: u64, threshold: u64) -> u64 {
        if self.shape.window == Window::Month {
            return month_retry_after(self.shape.month_anchor_day, now_ms);
        }
        let key = self.key(now_ms);
        if limiter.fixed {
            return bucket_end(key, self.shape.basis_ms, self.shape.anchor_ms)
                .saturating_sub(now_ms)
                .max(1)
                .min(limiter.window.width_ms());
        }
        // Rolling: walk buckets oldest-first, cumulatively removing each
        // bucket's usage, and stop at the first departure that takes usage
        // below the limit — that is the earliest instant a retry can pass.
        // (Newest-first, as this once read, reports the *latest* departure
        // whenever removing the newest bucket alone would suffice.) Bucket
        // `k` stops counting when bucket `k + span` starts, i.e. at
        // `anchor + (k + span) * basis`, never before its entries have aged
        // a full window.
        let mut remaining = self.used(now_ms);
        for offset in (0..self.shape.span as i64).rev() {
            remaining = remaining.saturating_sub(self.ring.get(key - offset));
            if remaining < threshold {
                // Clamp to the window itself: the ring span is one
                // bucket past the window (so entries are never
                // forgotten early), which made the advertised
                // Retry-After exceed the window it names — a daily
                // limit quoted 24h10m, a minute limit 60.1s. A client
                // honouring the clamped value may land inside the
                // lingering bucket and get a fresh, tiny Retry-After;
                // quoting past the window is the dishonest number.
                return rolling_exit_ms(
                    key - offset,
                    self.shape.span,
                    self.shape.basis_ms,
                    self.shape.anchor_ms,
                )
                .saturating_sub(now_ms)
                .max(1)
                .min(limiter.window.width_ms());
            }
        }
        // limit == 0 (always blocked) or a saturated sum: the whole window has
        // to drain.
        rolling_exit_ms(
            key,
            self.shape.span,
            self.shape.basis_ms,
            self.shape.anchor_ms,
        )
        .saturating_sub(now_ms)
        .max(1)
        .min(limiter.window.width_ms())
    }
}

#[derive(Default)]
struct AccountState {
    counters: Vec<(&'static str, Counter)>,
    in_flight: u64,
    /// Bumped by a reset or a limit shape change. Permits carry the
    /// generation they were admitted under; a stale one settles as a no-op.
    generation: u64,
    /// False only for a reset tombstone nobody has touched since, so
    /// `reset` counts cleared accounts the way removing the entry did.
    active: bool,
}

impl AccountState {
    /// Start a new generation: stale permits stop settling against this
    /// entry, and the in-flight count they would have decremented is
    /// zeroed with them so it cannot leak.
    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.in_flight = 0;
    }

    /// Drop counters for limits that are no longer configured. Removing a
    /// limit is a shape change: permits admitted under it must not settle
    /// against the counters (or slot count) that replace it.
    fn prune_to(&mut self, limiters: &[Limiter]) {
        let before = self.counters.len();
        self.counters
            .retain(|(name, _)| limiters.iter().any(|l| l.name == *name));
        if self.counters.len() != before {
            self.bump_generation();
        }
    }

    /// Index of the counter for `limiter`, creating or resetting it as needed.
    /// A shape change resets that counter and bumps the generation, so a
    /// permit admitted under the old shape cannot decrement the new
    /// generation's in-flight count or charge its counters.
    fn ensure(&mut self, limiter: &Limiter) -> usize {
        let shape = Shape::of(limiter);
        if let Some(index) = self.counters.iter().position(|(n, _)| *n == limiter.name) {
            if self.counters[index].1.shape != shape {
                self.counters[index].1 = Counter::new(limiter);
                self.bump_generation();
            }
            index
        } else {
            self.counters.push((limiter.name, Counter::new(limiter)));
            self.counters.len() - 1
        }
    }
}

// ---------------------------------------------------------------------------
// Time arithmetic
// ---------------------------------------------------------------------------

/// Bucket index on the grid `anchor, anchor + width, ...`, using Euclidean
/// division so timestamps before the anchor still land in the right bucket.
fn bucket_key(now_ms: u64, width_ms: u64, anchor_ms: u64) -> i64 {
    if width_ms == 0 {
        return 0;
    }
    let elapsed = now_ms as i128 - anchor_ms as i128;
    (elapsed.div_euclid(width_ms as i128)) as i64
}

/// Epoch millis of the first instant with `weekday` (0 = Sunday) at
/// `time_of_day_ms`: the origin a weekday-anchored weekly grid counts from.
///
/// 1970-01-01 was a Thursday (weekday 4), so the grid starts up to six days
/// after the epoch instead of at it. `time_of_day_ms` stays inside the day, so
/// an instant one hour before "Monday 09:00" is in the previous week's bucket.
fn weekday_anchor_ms(weekday: u8, time_of_day_ms: u64) -> u64 {
    let shift_days = (i64::from(weekday % 7) - 4).rem_euclid(7) as u64;
    shift_days * 86_400_000 + time_of_day_ms
}

fn bucket_end(key: i64, width_ms: u64, anchor_ms: u64) -> u64 {
    let end = anchor_ms as i128 + (key as i128 + 1) * width_ms as i128;
    end.clamp(0, u64::MAX as i128) as u64
}

fn rolling_exit_ms(key: i64, span: usize, basis_ms: u64, anchor_ms: u64) -> u64 {
    let exit = anchor_ms as i128 + (key as i128 + span as i128) * basis_ms as i128;
    exit.clamp(0, u64::MAX as i128) as u64
}

fn utc_date(now_ms: u64) -> (i64, u32, u32) {
    let days = (now_ms / 86_400_000) as i64;
    let (year, month, day) = civil_from_days(days);
    (year, month, day)
}

fn month_key(now_ms: u64, anchor_day: Option<u32>) -> i64 {
    let (year, month, day) = utc_date(now_ms);
    let index = year * 12 + i64::from(month) - 1;
    match anchor_day {
        None => index,
        Some(anchor) => {
            if day >= anchor.clamp(1, 28) {
                index
            } else {
                index - 1
            }
        }
    }
}

fn month_retry_after(anchor_day: Option<u32>, now_ms: u64) -> u64 {
    let (year, month, day) = utc_date(now_ms);
    let boundary_days = match anchor_day {
        None => {
            let (next_year, next_month) = if month == 12 {
                (year + 1, 1)
            } else {
                (year, month + 1)
            };
            days_from_civil(next_year, next_month, 1)
        }
        Some(anchor) => {
            let anchor = anchor.clamp(1, 28);
            if day < anchor {
                days_from_civil(year, month, anchor)
            } else {
                let (next_year, next_month) = if month == 12 {
                    (year + 1, 1)
                } else {
                    (year, month + 1)
                };
                days_from_civil(next_year, next_month, anchor)
            }
        }
    };
    (boundary_days.max(0) as u64)
        .saturating_mul(86_400_000)
        .saturating_sub(now_ms)
        .max(1)
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to (y, m, d).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    crate::time::civil_from_days(days)
}

/// Inverse of [`civil_from_days`].
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    crate::time::days_from_civil(year, month, day)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "openai";

    /// Epoch millis for a UTC instant.
    fn ts(year: i64, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> u64 {
        let days = days_from_civil(year, month, day);
        ((days as u64) * 86_400 + u64::from(hour * 3_600 + minute * 60 + second)) * 1_000
    }

    fn tracker_for(set: LimitSet) -> QuotaTracker {
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), set);
        QuotaTracker::new(limits)
    }

    fn pool(id: &str, members: &[&str], limits: LimitSet) -> QuotaPool {
        QuotaPool {
            id: id.to_string(),
            name: String::new(),
            members: members
                .iter()
                .map(|connection_id| PoolMember {
                    provider: Some(P.to_string()),
                    connection_id: connection_id.to_string(),
                })
                .collect(),
            limits,
            enabled: true,
        }
    }

    #[test]
    fn a_pool_budget_is_shared_across_members() {
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.rpm = Some(2);
        limits
            .pools
            .push(pool("shared", &["conn-a", "conn-b"], set));
        let tracker = QuotaTracker::new(limits);
        let now = ts(2026, 6, 15, 12, 0, 0);
        // No account/provider set at all: the pool alone governs members.
        drop(tracker.try_acquire(P, "conn-a", now).unwrap());
        drop(tracker.try_acquire(P, "conn-b", now).unwrap());
        assert!(
            matches!(
                tracker.try_acquire(P, "conn-a", now),
                Err(Verdict::Exhausted { limit: "rpm", .. })
            ),
            "either member hits the shared ceiling"
        );
        assert!(matches!(
            tracker.check(P, "conn-b", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        assert_eq!(
            tracker.check(P, "conn-outside", now),
            Verdict::Allowed,
            "non-members are untouched"
        );
        assert_eq!(tracker.pool_used("shared", "rpm", now), Some(2.0));
        assert_eq!(tracker.pool_headroom(P, "conn-a", now), Some(0.0));
        assert_eq!(tracker.pool_headroom(P, "conn-outside", now), None);
        // Resetting one member clears the shared counters.
        assert_eq!(tracker.reset(Some(P), Some("conn-a")), 1);
        assert_eq!(tracker.check(P, "conn-b", now), Verdict::Allowed);
    }

    #[test]
    fn a_pool_refusal_charges_nothing_to_the_account() {
        let mut limits = QuotaLimits::default();
        let mut account = LimitSet::default();
        account.rpm = Some(100);
        limits.provider_defaults.insert(P.to_string(), account);
        let set = LimitSet {
            rpm: Some(1),
            ..Default::default()
        };
        limits
            .pools
            .push(pool("shared", &["conn-a", "conn-b"], set));
        let tracker = QuotaTracker::new(limits);
        let now = ts(2026, 6, 15, 12, 0, 0);
        drop(tracker.try_acquire(P, "conn-b", now).unwrap());
        assert!(tracker.try_acquire(P, "conn-a", now).is_err());
        assert_eq!(
            tracker.used(P, "conn-a", "rpm", now),
            Some(0),
            "atomic admission: pool refusal must not charge the account"
        );
    }

    #[test]
    fn neuron_and_usd_units_convert_settled_tokens() {
        // 10 neurons/day at 0.02 neurons per 1k tokens: a 250k-token
        // request costs 5 neurons.
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.tpd = Some(10);
        set.unit = QuotaUnit::Neurons;
        set.units_per_1k_tokens = Some(0.02);
        limits.pools.push(pool("cf", &["conn-a", "conn-b"], set));
        let tracker = QuotaTracker::new(limits);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let permit = tracker
            .try_acquire_with_reservation(P, "conn-a", now, 250_000)
            .unwrap();
        assert_eq!(
            tracker.pool_used("cf", "tpd", now),
            Some(5.0),
            "reservation converts"
        );
        permit.release_at(now, 200_000, 50_000);
        assert_eq!(
            tracker.pool_used("cf", "tpd", now),
            Some(5.0),
            "settlement reconciles"
        );
        let permit = tracker.try_acquire(P, "conn-b", now).unwrap();
        permit.release_at(now, 250_000, 0);
        assert_eq!(tracker.pool_used("cf", "tpd", now), Some(10.0));
        assert!(
            matches!(
                tracker.check(P, "conn-a", now),
                Verdict::Exhausted { limit: "tpd", .. }
            ),
            "shared neuron budget spent by both members"
        );

        // USD with milli precision: $5/day at $0.003 per 1k tokens.
        let mut limits = QuotaLimits::default();
        let mut set = LimitSet::default();
        set.tpd = Some(5);
        set.unit = QuotaUnit::Usd;
        set.units_per_1k_tokens = Some(0.003);
        limits.accounts.insert("conn-a".to_string(), set);
        let tracker = QuotaTracker::new(limits);
        let permit = tracker.try_acquire(P, "conn-a", now).unwrap();
        permit.release_at(now, 100_000, 0);
        assert_eq!(
            tracker.used(P, "conn-a", "tpd", now),
            Some(300),
            "100k tokens at $0.003/1k = $0.300 = 300 milli-dollars"
        );
    }

    #[test]
    fn check_is_read_only_and_creates_no_entry() {
        let set = LimitSet {
            rpm: Some(1),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
        assert!(
            tracker.lock_state().is_empty(),
            "a denied/read check must not create counters"
        );
        let permit = tracker.try_acquire(P, "acct", now).unwrap();
        permit.release_at(now, 0, 0);
        assert!(matches!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
    }

    #[test]
    fn check_with_reserve_mirrors_admission_fit_test() {
        let set = LimitSet {
            tpm: Some(1_000),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let permit = tracker.try_acquire(P, "acct", now).unwrap();
        permit.release_at(now, 900, 0);
        // Healthy for a small request, exhausted for one whose
        // reserve cannot fit the partly-spent window — admission
        // and the readonly check must agree.
        assert_eq!(
            tracker.check_with_reserve(P, "acct", now, TokenReserve::declared(50, 0)),
            Verdict::Allowed
        );
        assert!(matches!(
            tracker.check_with_reserve(P, "acct", now, TokenReserve::declared(200, 0)),
            Verdict::Exhausted { limit: "tpm", .. }
        ));
        assert!(tracker
            .try_acquire_with_reservation(P, "acct", now, 200)
            .is_err());
    }

    #[test]
    fn requests_unit_makes_token_side_budgets_count_requests() {
        let mut set = LimitSet::default();
        set.tpd = Some(2);
        set.unit = QuotaUnit::Requests;
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        for _ in 0..2 {
            let permit = tracker
                .try_acquire_with_reservation(P, "acct", now, 999_999)
                .unwrap();
            permit.release_at(now, 999_999, 0);
        }
        assert_eq!(tracker.used(P, "acct", "tpd", now), Some(2));
        assert!(matches!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted { limit: "tpd", .. }
        ));
    }

    #[test]
    fn pools_and_units_persist_and_disabled_pools_do_not_enforce() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let dir = tempfile::tempdir().unwrap();
        let mut limits = QuotaLimits::default();
        let set = LimitSet {
            rpm: Some(1),
            unit: QuotaUnit::Neurons,
            units_per_1k_tokens: Some(1.5),
            ..Default::default()
        };
        let mut shared = pool("shared", &["conn-a"], set);
        limits.pools.push(shared.clone());
        limits.save(dir.path()).unwrap();
        let tracker = QuotaTracker::load(dir.path());
        assert_eq!(tracker.limits(), limits, "pool + unit metadata round-trip");
        let now = now_ms();
        drop(tracker.try_acquire(P, "conn-a", now).unwrap());
        {
            // The writer gate is process-global and a force flush
            // skips while another thread's restore holds it, so a
            // parallel gate test would silently drop this write.
            // Owning the gate makes the flush deterministic
            // (held-by-other semantics let the owner proceed).
            let _gate = crate::server::backup::restore_writer_gate();
            tracker.flush_usage();
        }
        let reloaded = QuotaTracker::load(dir.path());
        assert_eq!(
            reloaded.pool_used("shared", "rpm", now_ms()),
            Some(1.0),
            "pool usage counters survive restart"
        );
        shared.enabled = false;
        let mut limits = QuotaLimits::default();
        limits.pools.push(shared);
        let tracker = QuotaTracker::new(limits);
        for _ in 0..3 {
            assert!(tracker.try_acquire(P, "conn-a", now).is_ok());
        }
    }

    #[test]
    fn pool_and_unit_validation_refuses_bad_shapes() {
        let mut set = LimitSet::default();
        set.tpd = Some(10);
        set.unit = QuotaUnit::Neurons;
        assert!(set.validate_unit("pool 'x'").is_err(), "rate required");
        set.units_per_1k_tokens = Some(0.0);
        assert!(set.validate_unit("pool 'x'").is_err(), "rate must be > 0");
        set.units_per_1k_tokens = Some(1.0);
        assert!(set.validate_unit("pool 'x'").is_ok());
        assert!(pool("bad id!", &["a"], LimitSet::default())
            .validate()
            .is_err());
        assert!(pool("ok", &[], LimitSet::default()).validate().is_err());
        assert!(pool("ok", &["a", "a"], LimitSet::default())
            .validate()
            .is_err());
        let mut limits = QuotaLimits::default();
        limits.pools.push(pool("dup", &["a"], LimitSet::default()));
        limits.pools.push(pool("dup", &["b"], LimitSet::default()));
        assert!(limits.validate().is_err(), "duplicate pool ids");
    }

    #[test]
    fn small_tpm_cap_assumed_reserve_serves_and_fit_ra_is_window() {
        // Roxy r28: rpm5/tpm50, 10tok/req, no max_tokens served 1
        // then 429 RA1 (reserve = whole cap; fit RA assumed
        // used>=limit). Assumed output now caps at cap/10 and the
        // fit RA waits for room for the reserve.
        let set = LimitSet {
            rpm: Some(5),
            tpm: Some(50),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 30);
        for i in 0..5 {
            let permit = tracker
                .try_acquire_with_token_reserve(P, "acct", now + i, TokenReserve::assumed(5, 4096))
                .unwrap_or_else(|v| panic!("request {} must serve: {v:?}", i + 1));
            permit.release_at(now + i, 5, 5);
        }
        // Declared reserve larger than remaining: RA is the window
        // drain (~60s), never ~1s.
        let set = LimitSet {
            tpm: Some(50),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let permit = tracker.try_acquire(P, "acct", now).unwrap();
        permit.release_at(now, 10, 0);
        match tracker.try_acquire_with_token_reserve(P, "acct", now, TokenReserve::declared(5, 59))
        {
            Err(Verdict::Exhausted {
                retry_after_ms,
                limit,
            }) => {
                assert_eq!(limit, "tpm");
                assert!(retry_after_ms > 30_000, "fit RA {retry_after_ms}ms lies");
            }
            other => panic!(
                "declared oversize reserve must refuse: {:?}",
                other.map(|_| ())
            ),
        }
        // Reserve > whole quota, empty window: admit once, then RA
        // is the window drain for successors.
        let set = LimitSet {
            tpm: Some(50),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let permit = tracker
            .try_acquire_with_token_reserve(P, "acct", now, TokenReserve::declared(5, 100_000))
            .expect("empty window admits one oversize request");
        permit.release_at(now, 5, 5);
        match tracker.try_acquire_with_token_reserve(
            P,
            "acct",
            now,
            TokenReserve::declared(5, 100_000),
        ) {
            Err(Verdict::Exhausted { retry_after_ms, .. }) => {
                assert!(retry_after_ms > 30_000, "RA {retry_after_ms}ms");
            }
            other => panic!("second oversize must refuse: {:?}", other.map(|_| ())),
        }
        // Declared zero output reserves prompt only.
        assert_eq!(TokenReserve::declared(5, 0).effective_for_cap(50), 5);
        assert_eq!(TokenReserve::assumed(5, 4096).effective_for_cap(1000), 105);
        assert_eq!(
            TokenReserve::declared(5, 100_000).effective_for_cap(1000),
            100_005
        );
    }

    #[test]
    fn rolling_rpm_window_slides_by_the_second() {
        let mut set = LimitSet::default();
        set.rpm = Some(5);
        let tracker = tracker_for(set);
        let burst = ts(2026, 6, 15, 12, 0, 30);
        for _ in 0..5 {
            tracker.acquire(P, "acct", burst);
        }

        // The burst bucket is counted for a full minute and then some: the
        // ring holds one 100ms bucket past the window, so the retry wait is
        // 60s plus that bucket rather than an early forget.
        assert_eq!(
            tracker.check(P, "acct", burst),
            Verdict::Exhausted {
                retry_after_ms: 60_000,
                limit: "rpm"
            }
        );
        // Still inside the trailing minute one millisecond before it slides.
        assert!(matches!(
            tracker.check(P, "acct", burst + 59_999),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // The calendar-minute boundary does NOT clear a rolling window.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 15, 12, 1, 0)),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // Nor does the exact 60s mark forget the burst early...
        assert!(matches!(
            tracker.check(P, "acct", burst + 60_000),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // ...but one bucket width later the window has moved past it.
        assert_eq!(tracker.check(P, "acct", burst + 60_100), Verdict::Allowed);
    }

    fn anchored_daily_set() -> LimitSet {
        let mut set = LimitSet::default();
        set.rpd = Some(3);
        set.windows.rpd = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: None,
        };
        set
    }

    #[test]
    fn fixed_daily_window_anchored_at_nine_resets_at_nine() {
        let tracker = tracker_for(anchored_daily_set());
        let ten_am = ts(2026, 6, 15, 10, 0, 0);
        for _ in 0..3 {
            tracker.acquire(P, "acct", ten_am);
        }

        assert!(matches!(
            tracker.check(P, "acct", ten_am + 1_000),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        // Midnight on the 16th is still inside the 09:00-to-09:00 bucket.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 16, 0, 0, 0)),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 16, 8, 59, 59)),
            Verdict::Exhausted {
                retry_after_ms: 1_000,
                limit: "rpd"
            }
        );
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 16, 9, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn fixed_daily_window_put_before_the_anchor_stays_in_the_old_bucket() {
        let tracker = tracker_for(anchored_daily_set());
        let eight_am = ts(2026, 6, 15, 8, 0, 0);
        for _ in 0..3 {
            tracker.acquire(P, "acct", eight_am);
        }
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 15, 8, 30, 0)),
            Verdict::Exhausted { limit: "rpd", .. }
        ));
        // 09:00 opens a fresh day, so the pre-anchor burst no longer counts.
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 15, 9, 0, 0)),
            Verdict::Allowed
        );
    }

    /// "Weekly, resets Monday 09:00": two instants a week apart with the same
    /// weekday and time share a bucket, and the hour before the anchor is still
    /// the previous week. Without the weekday the grid stays epoch-anchored
    /// (Thursday), which is the mismatch this field exists to remove.
    #[test]
    fn weekly_fixed_window_honours_the_weekday_anchor() {
        let mut set = LimitSet::default();
        set.rpw = Some(2);
        set.windows.rpw = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: Some(1),
        };
        let tracker = tracker_for(set);
        // 2026-06-15 is a Monday.
        let monday_ten = ts(2026, 6, 15, 10, 0, 0);
        tracker.acquire(P, "acct", monday_ten);
        tracker.acquire(P, "acct", monday_ten);
        assert!(matches!(
            tracker.check(P, "acct", monday_ten),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // The reset lands on Monday 09:00 and not on the epoch's Thursday:
        // from 10:00 the remaining wait is 6d23h, not a whole week.
        assert_eq!(
            tracker.check(P, "acct", monday_ten),
            Verdict::Exhausted {
                retry_after_ms: 604_800_000 - 3_600_000,
                limit: "rpw"
            }
        );
        // Anywhere later inside the same week is the same bucket.
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 17, 12, 0, 0)),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // Eight hours into the next Monday is still the old week...
        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 6, 22, 8, 0, 0)),
            Verdict::Exhausted { limit: "rpw", .. }
        ));
        // ...and the anchor itself opens a fresh budget.
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 6, 22, 10, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn reset_clears_counters_without_touching_the_limits() {
        let set = LimitSet {
            rpm: Some(1),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        tracker.acquire(P, "acct-a", now);
        tracker.acquire(P, "acct-b", now);
        assert!(matches!(
            tracker.check(P, "acct-a", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));

        assert_eq!(tracker.reset(Some(P), Some("acct-a")), 1);
        assert_eq!(tracker.check(P, "acct-a", now), Verdict::Allowed);
        // The sibling account keeps its budget; only the named key was cleared.
        assert!(matches!(
            tracker.check(P, "acct-b", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // check is read-only and does not re-create acct-a's entry;
        // only acct-b's entry remains to drop.
        assert_eq!(tracker.reset(None, None), 1);
        assert_eq!(tracker.check(P, "acct-b", now), Verdict::Allowed);
        // The configuration is untouched by a reset.
        assert_eq!(tracker.limits().provider_defaults[P].rpm, Some(1));
    }

    #[test]
    fn monthly_counter_is_a_utc_calendar_month() {
        let mut set = LimitSet::default();
        set.rp_month = Some(2);
        let tracker = tracker_for(set);
        let burst = ts(2026, 1, 31, 23, 0, 0);
        tracker.acquire(P, "acct", burst);
        tracker.acquire(P, "acct", burst);

        assert_eq!(
            tracker.check(P, "acct", ts(2026, 1, 31, 23, 59, 59)),
            Verdict::Exhausted {
                retry_after_ms: 1_000,
                limit: "rp_month"
            }
        );
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 2, 1, 0, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn monthly_counter_can_anchor_on_a_day_of_month() {
        let mut set = LimitSet::default();
        set.rp_month = Some(1);
        set.windows.rp_month = WindowMode::Fixed {
            anchor_minute: 15,
            anchor_weekday: None,
        };
        let tracker = tracker_for(set);
        tracker.acquire(P, "acct", ts(2026, 1, 20, 12, 0, 0));

        assert!(matches!(
            tracker.check(P, "acct", ts(2026, 2, 14, 23, 59, 59)),
            Verdict::Exhausted {
                limit: "rp_month",
                ..
            }
        ));
        assert_eq!(
            tracker.check(P, "acct", ts(2026, 2, 15, 0, 0, 0)),
            Verdict::Allowed
        );
    }

    #[test]
    fn tokens_are_counted_only_on_release() {
        let set = LimitSet {
            tpm: Some(1_000),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let permit = tracker.acquire(P, "acct", now);

        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);

        permit.release_at(now, 600, 500);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(1_100));
        assert_eq!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted {
                retry_after_ms: 60_000,
                limit: "tpm"
            }
        );
    }

    #[test]
    fn in_flight_cap_yields_busy_only_when_rps_or_tps_is_set() {
        let mut rpm_only = LimitSet::default();
        rpm_only.rpm = Some(100);
        let tracker = tracker_for(rpm_only);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let first = tracker.acquire(P, "acct", now);
        let second = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
        drop((first, second));

        let mut with_rps = LimitSet::default();
        with_rps.rps = Some(10);
        let tracker = tracker_for(with_rps);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
        let permit = tracker.acquire(P, "acct", now);
        assert_eq!(
            tracker.check(P, "acct", now),
            Verdict::Busy {
                retry_after_ms: 1_000
            }
        );
        drop(permit);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
    }

    #[test]
    fn account_override_replaces_provider_default_wholesale() {
        let mut defaults = LimitSet::default();
        defaults.rpm = Some(1);
        defaults.rps = Some(5);
        let mut override_set = LimitSet::default();
        override_set.rpm = Some(100);

        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), defaults);
        limits
            .accounts
            .insert("acct-heavy".to_string(), override_set);
        let tracker = QuotaTracker::new(limits);
        let now = ts(2026, 6, 15, 12, 0, 0);

        tracker.acquire(P, "acct-default", now);
        assert!(matches!(
            tracker.check(P, "acct-default", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));

        // The override keeps RPM=100 and drops the default's RPS=5, so two
        // concurrent requests are fine and RPS is not tracked at all.
        let first = tracker.acquire(P, "acct-heavy", now);
        let second = tracker.acquire(P, "acct-heavy", now);
        assert_eq!(tracker.check(P, "acct-heavy", now), Verdict::Allowed);
        assert_eq!(tracker.used(P, "acct-heavy", "rps", now), None);
        drop((first, second));
    }

    #[test]
    fn unknown_provider_is_always_allowed() {
        let tracker = QuotaTracker::new(QuotaLimits::default());
        let now = ts(2026, 6, 15, 12, 0, 0);
        assert_eq!(tracker.check("nobody", "acct", now), Verdict::Allowed);
        let permit = tracker.acquire("nobody", "acct", now);
        assert_eq!(tracker.in_flight("nobody", "acct"), 0);
        drop(permit);
        assert_eq!(tracker.used("nobody", "acct", "rpm", now), None);
    }

    #[test]
    fn release_is_idempotent() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        let permit = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        permit.release_at(now, 500, 0);
        permit.release_at(now, 500, 0);
        permit.release(500, 0); // wall-clock path, already released: no-op
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(500));
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);

        // Dropping an already released permit must not decrement again.
        drop(permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
    }

    #[test]
    fn dropping_an_unreleased_permit_returns_the_slot() {
        let mut set = LimitSet::default();
        set.tps = Some(10);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let permit = tracker.acquire(P, "acct", now);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        drop(permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.check(P, "acct", now), Verdict::Allowed);
    }

    #[test]
    fn limits_round_trip_through_an_atomic_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut limits = QuotaLimits::default();
        let mut account = LimitSet::default();
        account.tpm = Some(90_000);
        account.rpw = Some(3);
        account.windows.rpw = WindowMode::Fixed {
            anchor_minute: 540,
            anchor_weekday: Some(1),
        };
        limits.accounts.insert("conn-1".to_string(), account);

        limits.save(dir.path()).unwrap();
        assert!(!dir.path().join("quota-limits.json.tmp").exists());

        let back = QuotaLimits::load(dir.path());
        assert_eq!(back.accounts["conn-1"].rpw, Some(3));
        assert_eq!(
            back.accounts["conn-1"].windows.rpw,
            WindowMode::Fixed {
                anchor_minute: 540,
                anchor_weekday: Some(1)
            }
        );
        assert_eq!(back.queue_wait_ms, 5_000);

        // Missing file and corrupt file both mean "no limits".
        assert!(QuotaLimits::load(&dir.path().join("missing"))
            .provider_defaults
            .is_empty());
        let corrupt = tempfile::tempdir().unwrap();
        std::fs::write(QuotaLimits::path_in(corrupt.path()), "{not json").unwrap();
        assert!(QuotaLimits::load(corrupt.path())
            .provider_defaults
            .is_empty());
        // …but the corrupt document is quarantined, not left in place
        // for the next save to silently overwrite.
        assert!(!QuotaLimits::path_in(corrupt.path()).exists());
        assert!(std::fs::read_dir(corrupt.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains("corrupt")));
    }

    #[test]
    fn limits_persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields at every nesting level: a save
        // must refuse and leave the file byte-identical, like the
        // sibling stores. Alias spellings are known, so they are
        // not named as unknown.
        let dir = tempfile::tempdir().unwrap();
        let path = QuotaLimits::path_in(dir.path());
        let stored = r#"{"providerDefaults":{},"accounts":{"conn-1":{"rpm":10,"rp_month":100,"future_limit":1,"windows":{"rpm":{"fixed":{"anchor_minute":540,"future_anchor":1}},"future_window":"rolling"}}},"pools":[{"id":"shared","name":"","members":[{"provider":"p","connection_id":"conn-1","future_member":1}],"limits":{"tpm":1000,"future_pool_limit":1},"enabled":true,"future_pool":1}],"queueWaitMs":5000,"future_top_field":1}"#;
        std::fs::write(&path, stored).unwrap();
        let mut limits = QuotaLimits::load(dir.path());
        limits.queue_wait_ms = 6_000;
        let err = limits.save(dir.path()).unwrap_err().to_string();
        for label in [
            "future_top_field",
            "accounts.future_limit",
            "accounts.windows.future_window",
            "accounts.windows.rpm.fixed.future_anchor",
            "pools.future_pool",
            "pools.members.future_member",
            "pools.limits.future_pool_limit",
        ] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        for alias in ["rp_month", "anchor_minute", "connection_id"] {
            assert!(!err.contains(alias), "alias named unknown: {err}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        // An alias-only document is known throughout: it persists
        // and normalises to the canonical spellings.
        std::fs::write(
            &path,
            r#"{"providerDefaults":{},"accounts":{"conn-1":{"rp_month":100,"units_per_1k_tokens":1.5,"windows":{"rpw":{"fixed":{"anchor_minute":540,"anchor_weekday":1}}}}},"pools":[{"id":"shared","members":[{"connection_id":"conn-1"}],"limits":{"tp_month":1000},"enabled":true}],"queueWaitMs":5000}"#,
        )
        .unwrap();
        let limits = QuotaLimits::load(dir.path());
        limits.save(dir.path()).unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("\"rpMonth\""), "{saved}");
        assert!(saved.contains("\"connectionId\""), "{saved}");
    }

    #[test]
    fn window_modes_parse_from_json() {
        let json = r#"{
            "providerDefaults": {
                "p": { "rpm": 60, "windows": { "rpm": { "fixed": { "anchorMinute": 540 } } } }
            },
            "queueWaitMs": 250
        }"#;
        let limits: QuotaLimits = serde_json::from_str(json).unwrap();
        let set = &limits.provider_defaults["p"];
        assert_eq!(set.rpm, Some(60));
        assert_eq!(
            set.windows.rpm,
            WindowMode::Fixed {
                anchor_minute: 540,
                anchor_weekday: None
            }
        );
        assert_eq!(limits.queue_wait_ms, 250);
    }

    #[test]
    fn calendar_helpers_agree_with_known_dates() {
        assert_eq!(ts(2026, 1, 1, 0, 0, 0), 20_454 * 86_400_000);
        assert_eq!(ts(2026, 6, 15, 0, 0, 0), 20_619 * 86_400_000);
        assert_eq!(civil_from_days(20_619), (2026, 6, 15));
        assert_eq!(days_from_civil(2026, 6, 15), 20_619);
        assert_eq!(month_key(ts(2026, 1, 1, 0, 0, 0), None), 2026 * 12);
        assert_eq!(month_key(ts(2025, 12, 31, 23, 59, 59), None), 2026 * 12 - 1);
    }

    /// `try_acquire` is the atomic form of `check` + `acquire`: it charges on
    /// success and charges nothing on a refusal, so a concurrent request can
    /// never take the slot the decision just saw free.
    #[test]
    fn try_acquire_refuses_without_charging() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        let tracker = tracker_for(set);
        let t = ts(2026, 6, 15, 12, 0, 30);
        let held = tracker
            .try_acquire(P, "acct", t)
            .expect("the first request is admitted");
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        // The in-flight cap is a hard wall: the second call is refused before
        // it can charge the counter.
        assert!(matches!(
            tracker.try_acquire(P, "acct", t),
            Err(Verdict::Busy { .. })
        ));
        assert_eq!(
            tracker.used(P, "acct", "rps", t),
            Some(1),
            "a refused call must not spend budget"
        );
        drop(held);
        assert_eq!(tracker.in_flight(P, "acct"), 0);

        // An exhausted request budget is reported as exhaustion, with the
        // latest reset across violated limits, and likewise charges nothing.
        let mut rpm = LimitSet::default();
        rpm.rpm = Some(1);
        let tracker = tracker_for(rpm);
        drop(tracker.try_acquire(P, "acct", t).expect("first request"));
        match tracker.try_acquire(P, "acct", t) {
            Err(Verdict::Exhausted {
                retry_after_ms,
                limit,
            }) => {
                assert_eq!(limit, "rpm");
                assert!(retry_after_ms > 0);
            }
            _ => panic!("the spent minute budget must refuse the second request"),
        }
        assert_eq!(tracker.used(P, "acct", "rpm", t), Some(1));
    }

    /// The streaming shape: the dispatcher admits, clones the permit into
    /// the pump and drops its own clone at the headers. The slot must stay
    /// held — and the token charge stay open — until the pump settles with
    /// the final usage, not come back when the response starts.
    #[test]
    fn stream_permit_holds_the_slot_until_the_pump_settles() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        let permit = tracker.try_acquire(P, "acct", now).expect("admitted");
        let pump_permit = permit.clone();
        drop(permit); // headers sent; the pump is still running
        assert_eq!(tracker.in_flight(P, "acct"), 1, "slot held for the stream");
        assert!(matches!(
            tracker.check(P, "acct", now),
            Verdict::Busy { .. }
        ));
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));

        pump_permit.release_at(now + 5_000, 300, 200);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(
            tracker.used(P, "acct", "tpm", now + 5_000),
            Some(500),
            "final stream usage is charged"
        );
        // Settling again (or dropping after settling) changes nothing.
        pump_permit.release_at(now + 5_000, 300, 200);
        drop(pump_permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now + 5_000), Some(500));
    }

    /// Error/drop paths settle exactly once: an explicit zero-usage release
    /// refunds the reservation, and dropping the last clone does the same
    /// when no release ever ran (aborted pump, cancelled request).
    #[test]
    fn settle_once_on_error_and_on_last_drop() {
        let mut set = LimitSet::default();
        set.tps = Some(10_000);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        // Error path: released with zero usage, reservation refunded.
        let permit = tracker
            .try_acquire_with_reservation(P, "acct", now, 800)
            .expect("admitted");
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(800));
        permit.release_at(now, 0, 0);
        permit.release_at(now, 500, 500); // second settle is a no-op
        drop(permit);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));
        assert_eq!(tracker.in_flight(P, "acct"), 0);

        // Drop path: one clone dropping settles nothing while another
        // lives; the last drop refunds and returns the slot.
        let permit = tracker
            .try_acquire_with_reservation(P, "acct", now, 800)
            .expect("admitted again");
        let pump_permit = permit.clone();
        drop(permit);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(800));
        drop(pump_permit);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));
    }

    /// A non-streamed reservation is visible to concurrent admission and
    /// reconciles to actual usage, even when settlement lands in a later
    /// window than the reservation.
    #[test]
    fn reservation_charges_at_admission_and_settles_actual() {
        let set = LimitSet {
            tpm: Some(1_000),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        let first = tracker
            .try_acquire_with_reservation(P, "acct", now, 800)
            .expect("first admitted");
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(800));
        // Fit test: 800 used + 800 reserved does not fit a 1000 cap,
        // so concurrent streams cannot overshoot by one reserve each.
        assert!(matches!(
            tracker.try_acquire_with_reservation(P, "acct", now, 800),
            Err(Verdict::Exhausted { limit: "tpm", .. })
        ));
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(800));

        first.release_at(now, 60, 40);
        let second = tracker
            .try_acquire_with_reservation(P, "acct", now, 800)
            .expect("100 actual + 800 reserved fits");
        second.release_at(now, 0, 0);
        assert_eq!(
            tracker.used(P, "acct", "tpm", now),
            Some(100),
            "reservations reconcile to actual usage"
        );

        // Settlement in a later window refunds the reservation bucket
        // instead of leaving a phantom charge behind it.
        let later = tracker
            .try_acquire_with_reservation(P, "acct", now, 500)
            .expect("admitted");
        later.release_at(now + 30_000, 10, 0);
        assert_eq!(
            tracker.used(P, "acct", "tpm", now + 30_000),
            Some(110),
            "the 500 reservation is refunded, leaving 100 + 10 actual"
        );
    }

    /// Reset during an in-flight stream: the fresh generation admits its own
    /// request, and the stale permit settling afterwards must neither
    /// decrement the fresh slot count nor charge the fresh counters.
    #[test]
    fn reset_during_in_flight_cannot_steal_the_new_slot() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);

        let stale = tracker.try_acquire(P, "acct", now).expect("admitted");
        assert_eq!(tracker.reset(Some(P), Some("acct")), 1);
        assert_eq!(tracker.in_flight(P, "acct"), 0);

        let fresh = tracker.try_acquire(P, "acct", now).expect("fresh admitted");
        assert_eq!(tracker.in_flight(P, "acct"), 1);

        stale.release_at(now, 900, 900);
        drop(stale);
        assert_eq!(
            tracker.in_flight(P, "acct"),
            1,
            "stale settlement must not steal the fresh slot"
        );
        assert_eq!(
            tracker.used(P, "acct", "tpm", now),
            Some(0),
            "stale usage must not charge the fresh counters"
        );

        fresh.release_at(now, 10, 5);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(15));
    }

    /// A limit shape change (here the TPM window mode) likewise starts a new
    /// generation: the old permit cannot decrement or charge the new one,
    /// and cannot reset the new counter back to its own shape.
    #[test]
    fn shape_change_during_in_flight_cannot_steal_the_new_slot() {
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.tpm = Some(1_000);
        let tracker = tracker_for(set.clone());
        let now = ts(2026, 6, 15, 12, 0, 0);

        let stale = tracker.try_acquire(P, "acct", now).expect("admitted");
        set.windows.tpm = WindowMode::Fixed {
            anchor_minute: 0,
            anchor_weekday: None,
        };
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), set);
        tracker.set_limits(limits);

        let fresh = tracker.try_acquire(P, "acct", now).expect("fresh admitted");
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        stale.release_at(now, 900, 900);
        drop(stale);
        assert_eq!(tracker.in_flight(P, "acct"), 1);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(0));

        fresh.release_at(now, 10, 0);
        assert_eq!(tracker.in_flight(P, "acct"), 0);
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(10));
    }

    /// Entries near the end of a bucket must still count just before their
    /// window fully elapses: the old exact-span ring forgot this burst a
    /// second early.
    #[test]
    fn rolling_window_does_not_forget_entries_early() {
        let set = LimitSet {
            rpm: Some(1),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let burst = ts(2026, 6, 15, 12, 0, 30) + 999;
        drop(tracker.acquire(P, "acct", burst));

        // 59.001s later the entry is still inside its minute...
        assert!(matches!(
            tracker.check(P, "acct", burst + 59_001),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // ...and at exactly 60s it has only just aged out, so the bucket
        // that holds it may linger one bucket width, never less.
        assert!(matches!(
            tracker.check(P, "acct", burst + 60_000),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        assert_eq!(tracker.check(P, "acct", burst + 60_100), Verdict::Allowed);
    }

    /// Several violated limits: `retry_after_ms` is the maximum across
    /// them and the named limit is the one resetting last, not whichever
    /// limiter happens to be evaluated first.
    #[test]
    fn retry_after_is_the_max_across_violated_limits() {
        let set = LimitSet {
            rpm: Some(1),
            rpd: Some(1),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        drop(tracker.acquire(P, "acct", now));

        // rpm resets in ~60s, rpd in ~24h: the verdict must wait for rpd.
        assert_eq!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted {
                // Clamped to the daily window: the 145-bucket ring
                // span quoted 24h10m for a 24h limit.
                retry_after_ms: 86_400_000,
                limit: "rpd"
            }
        );
        assert!(matches!(
            tracker.try_acquire(P, "acct", now),
            Err(Verdict::Exhausted { limit: "rpd", .. })
        ));

        // Busy plus exhausted: exhaustion is reported (queueing cannot help)
        // with a wait covering both.
        let mut set = LimitSet::default();
        set.rps = Some(10);
        set.rpm = Some(1);
        let tracker = tracker_for(set);
        let held = tracker.acquire(P, "acct", now);
        assert!(matches!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        drop(held);
    }
    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn rolling_retry_after_never_exceeds_its_window() {
        // Newest-bucket departure is the worst case: span is one
        // bucket past the window, so the raw exit quoted window +
        // bucket width (60.1s for rpm, 24h10m for rpd, 7d1h for rpw).
        for (set, limit, window_ms) in [
            (
                LimitSet {
                    rpm: Some(1),
                    ..Default::default()
                },
                "rpm",
                60_000,
            ),
            (
                LimitSet {
                    rpd: Some(1),
                    ..Default::default()
                },
                "rpd",
                86_400_000,
            ),
            (
                LimitSet {
                    rpw: Some(1),
                    ..Default::default()
                },
                "rpw",
                604_800_000,
            ),
        ] {
            let tracker = tracker_for(set);
            let now = ts(2026, 6, 15, 12, 0, 0);
            drop(tracker.acquire(P, "acct", now));
            match tracker.check(P, "acct", now) {
                Verdict::Exhausted {
                    retry_after_ms,
                    limit: got,
                } => {
                    assert_eq!(got, limit);
                    assert_eq!(
                        retry_after_ms, window_ms,
                        "{limit} Retry-After past its window"
                    );
                }
                other => panic!("{limit}: expected Exhausted, got {other:?}"),
            }
        }
    }

    #[test]
    fn usage_counters_survive_restart_and_expire() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let dir = tempfile::tempdir().unwrap();
        let mut set = LimitSet::default();
        set.rpm = Some(5);
        set.tpm = Some(1_000);
        set.tp_month = Some(10_000);
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), set);
        limits.save(dir.path()).unwrap();
        let now = now_ms();
        {
            let tracker = QuotaTracker::load(dir.path());
            for _ in 0..5 {
                let permit = tracker.acquire(P, "acct", now);
                permit.release_at(now, 60, 40);
            }
            // Own the process-global writer gate: a force flush
            // skips while a parallel test's restore holds it.
            let _gate = crate::server::backup::restore_writer_gate();
            tracker.flush_usage();
        }
        // Restart: same window, budget still spent.
        let tracker = QuotaTracker::load(dir.path());
        assert!(matches!(
            tracker.check(P, "acct", now),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        assert_eq!(tracker.used(P, "acct", "tpm", now), Some(500));
        assert_eq!(tracker.used(P, "acct", "tp_month", now), Some(500));
        // Two minutes later the minute windows have drained; month has not.
        assert_eq!(tracker.used(P, "acct", "rpm", now + 121_000), Some(0));
        assert_eq!(
            tracker.used(P, "acct", "tp_month", now + 121_000),
            Some(500)
        );
    }

    #[test]
    fn corrupt_usage_file_is_quarantined_and_fails_open() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(USAGE_FILE_NAME), "{nope").unwrap();
        let tracker = QuotaTracker::load(dir.path());
        assert_eq!(tracker.check(P, "acct", now_ms()), Verdict::Allowed);
        assert!(!dir.path().join(USAGE_FILE_NAME).exists());
        let quarantined = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains("corrupt"));
        assert!(quarantined);
    }

    /// A forced flush racing in-flight throttled saves must neither
    /// tear the usage file nor roll counters back: saves serialize,
    /// and the final flush snapshots every settled charge.
    #[test]
    fn concurrent_flush_and_settlement_never_tear_usage_file() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let dir = tempfile::tempdir().unwrap();
        let mut set = LimitSet::default();
        set.tpm = Some(10_000_000);
        let mut limits = QuotaLimits::default();
        limits.provider_defaults.insert(P.to_string(), set);
        limits.save(dir.path()).unwrap();
        let tracker = QuotaTracker::load(dir.path());
        let now = now_ms();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let tracker = tracker.clone();
                std::thread::spawn(move || {
                    for _ in 0..50 {
                        let permit = tracker.acquire(P, "acct", now);
                        permit.release_at(now, 10, 0);
                        tracker.flush_usage();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        // Own the process-global writer gate for the asserted
        // final flush (see usage_counters_survive_restart).
        let _gate = crate::server::backup::restore_writer_gate();
        tracker.flush_usage();
        drop(_gate);
        // File parses (not torn) and a restart sees every charge:
        // 8 threads x 50 releases x 10 tokens.
        let text = std::fs::read_to_string(dir.path().join(USAGE_FILE_NAME)).unwrap();
        let _: PersistedUsage = serde_json::from_str(&text).unwrap();
        let restarted = QuotaTracker::load(dir.path());
        assert_eq!(restarted.used(P, "acct", "tpm", now), Some(4_000));
    }

    /// The running total must always equal a brute-force ring sum, across
    /// adds to past/future buckets, reservation refunds, slot reuse, small
    /// and large time jumps, and time moving backwards.
    #[test]
    fn running_total_matches_ring_sum() {
        let shape = Shape {
            window: Window::Minute,
            basis_ms: 100,
            anchor_ms: 0,
            span: 601,
            month_anchor_day: None,
            unit: QuotaUnit::Tokens,
            rate_bits: 0,
            metric: Metric::Tokens,
        };
        let mut counter = Counter::with_ring(shape, Ring::with_len(shape.span));
        let brute = |counter: &Counter, now_ms: u64| {
            let key = counter.key(now_ms);
            (0..shape.span as i64)
                .map(|offset| counter.ring.get(key - offset))
                .fold(0u64, u64::saturating_add)
        };
        // Deterministic pseudo-random walk over operations and time.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut now = 1_767_225_600_000u64;
        for step in 0..2_000 {
            match next() % 5 {
                0 => {
                    let key = counter.key(now) + (next() % 5) as i64 - 2;
                    counter.add(key, next() % 1_000);
                }
                1 => {
                    let key = counter.key(now) - (next() % 700) as i64;
                    counter.sub(key, next() % 1_000);
                }
                2 => now += next() % 5_000,
                3 => now += next() % 300_000,
                _ => now = now.saturating_sub(next() % 120_000),
            }
            assert_eq!(
                counter.used(now),
                brute(&counter, now),
                "step {step} now {now}"
            );
        }
    }
    #[test]
    fn operator_cutoff_is_a_real_per_account_rpm_cap() {
        // No configured limits at all: the cutoff alone must gate.
        let tracker = QuotaTracker::new(QuotaLimits::default());
        tracker.set_provider_cutoffs(HashMap::from([(P.to_string(), 2)]));
        let now = ts(2026, 12, 19, 12, 0, 0);
        assert!(tracker.try_acquire(P, "conn-a", now).is_ok());
        assert!(tracker.try_acquire(P, "conn-a", now + 1).is_ok());
        assert!(matches!(
            tracker.try_acquire(P, "conn-a", now + 2),
            Err(Verdict::Exhausted { limit: "rpm", .. })
        ));
        assert!(matches!(
            tracker.check(P, "conn-a", now + 2),
            Verdict::Exhausted { limit: "rpm", .. }
        ));
        // Per-account: a sibling still has its own window.
        assert!(tracker.try_acquire(P, "conn-b", now + 2).is_ok());
        assert_eq!(tracker.used(P, "conn-a", "rpm", now + 2), Some(2));
        // Clearing the cutoff re-opens admission immediately.
        tracker.set_provider_cutoffs(HashMap::new());
        assert!(tracker.try_acquire(P, "conn-a", now + 3).is_ok());
        // A cutoff looser than a configured rpm never raises it.
        let tracker = tracker_for(LimitSet {
            rpm: Some(1),
            ..Default::default()
        });
        tracker.set_provider_cutoffs(HashMap::from([(P.to_string(), 100)]));
        assert_eq!(
            tracker.effective_limit_set(P, "conn-a").unwrap().rpm,
            Some(1)
        );
    }
    /// A cutoff install must linearize against admissions already
    /// queued on the state lock: either the queued verdict/charge
    /// completes first (and the install waits), or the install
    /// completes first and the queued call must then judge/charge
    /// under the new cap. The forbidden outcome is the install
    /// returning while a queued call still acts on the old cap —
    /// the operator was told the cutoff is live, yet admission
    /// charges over it. Holding `state` queues the admission
    /// deterministically between reading its budget sets and
    /// taking the state lock.
    #[test]
    fn cutoff_install_linearizes_against_queued_admission_and_check() {
        for check_only in [false, true] {
            let tracker = tracker_for(LimitSet {
                rpm: Some(100),
                ..Default::default()
            });
            let now = ts(2026, 12, 19, 12, 0, 0);
            // One request already spent: a cutoff of 1 leaves no room.
            tracker
                .try_acquire(P, "conn-a", now)
                .unwrap()
                .release_at(now, 0, 0);
            let state_guard = tracker.lock_state();
            let queued = {
                let tracker = tracker.clone();
                std::thread::spawn(move || {
                    if check_only {
                        tracker.check(P, "conn-a", now) == Verdict::Allowed
                    } else {
                        tracker.try_acquire(P, "conn-a", now).is_ok()
                    }
                })
            };
            // Wait until the queued call holds the limits read guard
            // (it is inside check/try_acquire), then let its trivial
            // budget-set read finish so it is parked on `state`.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while tracker.inner.limits.try_write().is_ok() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "queued call never started"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
            let (done_tx, done_rx) = std::sync::mpsc::channel();
            let setter = {
                let tracker = tracker.clone();
                std::thread::spawn(move || {
                    tracker.set_provider_cutoffs(HashMap::from([(P.to_string(), 1)]));
                    let _ = done_tx.send(());
                })
            };
            let installed_before_release = done_rx
                .recv_timeout(std::time::Duration::from_millis(150))
                .is_ok();
            drop(state_guard);
            let admitted = queued.join().unwrap();
            if !installed_before_release {
                done_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("cutoff install completes once admission drains");
            }
            setter.join().unwrap();
            assert!(
                !installed_before_release || !admitted,
                "check_only={check_only}: cutoff install returned before the \
                 queued call drained, yet it still acted on the old cap"
            );
            // Either linearization leaves the cutoff in force now.
            assert!(matches!(
                tracker.check(P, "conn-a", now),
                Verdict::Exhausted { limit: "rpm", .. }
            ));
            let expected_used = if admitted && !check_only { 2 } else { 1 };
            assert_eq!(tracker.used(P, "conn-a", "rpm", now), Some(expected_used));
        }
    }

    /// Reload swaps limits and counters as one step for admission:
    /// while the state lock is held by someone else, the new limits
    /// must not become visible over the old counters (an admission
    /// in that window would judge new limits against stale usage,
    /// then have its charge wiped by the counter swap).
    #[test]
    fn reload_swaps_limits_and_counters_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let mut restored = QuotaLimits::default();
        restored.provider_defaults.insert(
            P.to_string(),
            LimitSet {
                rpm: Some(1),
                ..Default::default()
            },
        );
        restored.save(dir.path()).unwrap();
        let tracker = tracker_for(LimitSet {
            rpm: Some(100),
            ..Default::default()
        });
        let now = ts(2026, 12, 19, 12, 0, 0);
        tracker
            .try_acquire(P, "conn-a", now)
            .unwrap()
            .release_at(now, 0, 0);
        let state_guard = tracker.lock_state();
        let reloader = {
            let tracker = tracker.clone();
            let data_dir = dir.path().to_path_buf();
            std::thread::spawn(move || tracker.reload(&data_dir))
        };
        // Poll for the forbidden observation: new limits readable
        // while the old counters are still installed (state held).
        // The fixed reload holds the limits write guard across the
        // counter swap, so reads block (try_read errs) instead.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while std::time::Instant::now() < deadline {
            if let Ok(limits) = tracker.inner.limits.try_read() {
                assert_ne!(
                    limits.provider_defaults[P].rpm,
                    Some(1),
                    "reload exposed new limits over old counters"
                );
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        drop(state_guard);
        reloader.join().unwrap();
        assert_eq!(tracker.limits().provider_defaults[P].rpm, Some(1));
        // Counters came with the limits: the pre-reload charge is
        // gone, so exactly one request fits the restored cap.
        assert_eq!(tracker.used(P, "conn-a", "rpm", now), Some(0));
        assert!(tracker.try_acquire(P, "conn-a", now).is_ok());
        assert!(tracker.try_acquire(P, "conn-a", now).is_err());
    }

    #[test]
    fn one_bad_field_salvages_valid_limits_and_anchors_validate() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            QuotaLimits::path_in(dir.path()),
            r#"{"providerDefaults":{"p":{"rpm":5,"tpm":"banana","mystery":1},"q":{"rpd":10}},"accounts":{"a":{"rpm":2,"windows":{"rpm":{"fixed":{"anchorMinute":1440}}}}}}"#,
        )
        .unwrap();
        let limits = QuotaLimits::load(dir.path());
        assert_eq!(limits.provider_defaults["p"].rpm, Some(5));
        assert_eq!(limits.provider_defaults["p"].tpm, None);
        assert_eq!(limits.provider_defaults["q"].rpd, Some(10));
        assert!(
            !limits.accounts.contains_key("a"),
            "bad anchor entry dropped alone"
        );
        let mut set = LimitSet::default();
        set.windows.rp_month = WindowMode::Fixed {
            anchor_minute: 29,
            anchor_weekday: None,
        };
        assert!(set.validate_unit("x").is_err());
        set.windows.rp_month = WindowMode::Fixed {
            anchor_minute: 15,
            anchor_weekday: Some(1),
        };
        assert!(set.validate_unit("x").is_err(), "weekday only weekly");
    }

    #[test]
    fn assumed_output_charges_full_but_fits_small_quota_sequentially() {
        let set = LimitSet {
            tpm: Some(1_000),
            ..Default::default()
        };
        let tracker = tracker_for(set);
        let now = ts(2026, 6, 15, 12, 0, 0);
        let first = tracker
            .try_acquire_with_token_reserve(P, "acct", now, TokenReserve::assumed(100, 4_096))
            .unwrap();
        // Concurrent herd sees the full assumed charge, not cap/10.
        assert!(tracker
            .try_acquire_with_token_reserve(P, "acct", now, TokenReserve::assumed(100, 4_096))
            .is_err());
        first.release_at(now, 100, 50);
        // Sequential small quota still serves after settlement.
        assert!(tracker
            .try_acquire_with_token_reserve(P, "acct", now, TokenReserve::assumed(100, 4_096))
            .is_ok());
    }
    #[test]
    fn usage_save_skips_while_a_restore_holds_the_writer_gate() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        let dir = tempfile::tempdir().unwrap();
        let tracker = QuotaTracker::load(dir.path());
        {
            // Restore runs on another thread in production; the
            // saver must skip (not block-then-write) while that
            // thread owns the gate. Same-thread ownership is the
            // legitimate pre-restore flush and does write.
            let _gate = crate::server::backup::restore_writer_gate();
            let other = tracker.clone();
            std::thread::spawn(move || other.flush_usage())
                .join()
                .unwrap();
            assert!(
                !dir.path().join(USAGE_FILE_NAME).exists(),
                "quota usage saver must not write during restore + reload"
            );
        }
        // Re-own the gate so a parallel holder cannot skip the
        // asserted landing flush either.
        let _gate = crate::server::backup::restore_writer_gate();
        tracker.flush_usage();
        assert!(
            dir.path().join(USAGE_FILE_NAME).exists(),
            "dirty state survives the skipped save and lands after"
        );
    }
}
