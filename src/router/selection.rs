//! Cache-aware smart account selection ("best of all worlds").
//!
//! Prompt caches live on the provider side, scoped to one account/org and
//! model. Rotating a multi-turn conversation across keys from different
//! accounts therefore re-ingests the whole prefix cold on every turn, while
//! pinning everything to one key burns that key's quota. This module is the
//! scored middle ground: one selection pass over the accounts that already
//! passed the hard filters (cooldown, pacing, user quota, model ban — those
//! stay in `chat_core::admit_account` and always win over affinity).
//!
//! Score components, highest first in influence:
//!   * cache affinity — a conversation pinned to this account (or to a
//!     configured same-org cache group) gets a bonus that grows with the
//!     estimated cached-prefix size: a 100k-token context is worth pinning
//!     hard, a 200-token one-shot is not worth distorting quota spread for;
//!   * quota headroom from the smart-429 learner + user limits (0..=1);
//!   * in-flight load, recent latency and error rate (EWMA per account);
//!   * operator priority (small bounded term, only for accounts the
//!     operator explicitly reordered — see [`priority_bonus`]);
//!   * relative provider cost (small tiebreak term);
//!   * rendezvous (highest-random-weight) assignment for *new*
//!     conversations, weighted by headroom, so fresh conversations spread
//!     deterministically across the pool instead of hammering key #1, and
//!     the same conversation keeps landing on the same account even before
//!     a pin is recorded.
//!
//! Hysteresis: the pinned account's bonus is the hysteresis. A challenger
//! only wins when its headroom/load advantage outweighs the affinity bonus,
//! or when the pinned account's headroom falls below the configured break
//! threshold (then affinity is ignored — quota survival beats cache). A
//! 429/quota failover re-pins to the sibling that served, recording the
//! cold-ingest cost; there is no automatic return to the original account
//! until its score clearly wins again, which prevents flapping.
//!
//! Privacy: pins are keyed by a SHA-256 hash of session id / prompt-cache
//! key / stable prefix (system + tools + first messages). Prompt text is
//! never stored, logged, or persisted — only the hash, the account key,
//! timestamps and an estimated prefix token count.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const FILE_NAME: &str = "selection-affinity.json";
/// Semantic restore validation for this store's persisted document.
pub fn validate_persisted_document(text: &str) -> Result<(), String> {
    serde_json::from_str::<Persisted>(text).map(|_| ()).map_err(|e| e.to_string())
}

const MAX_PINS: usize = 4096;
const MAX_ACCOUNT_STATS: usize = 4096;
/// Evict in batches when a bound is hit: evicting one entry per
/// insert made every new conversation at the cap pay a full
/// O(MAX_PINS) oldest-scan under the selection lock — per-request
/// work that grows with stored state (soak p50 drift). Batch
/// eviction amortizes the scan over the next batch of inserts.
const EVICT_BATCH: usize = 256;
const SAVE_THROTTLE_MS: u64 = crate::SAVE_THROTTLE_MS;
/// Assumed cache-read discount vs fresh ingestion, for savings estimates.
const CACHE_READ_DISCOUNT: f64 = 0.9;
/// Prefix tokens below which prompt cache is not worth pinning for
/// (matches `affinity_bonus`): tiny identical prompts must spread,
/// not herd onto one account with fabricated cache savings.
pub const AFFINITY_MIN_PREFIX_TOKENS: u64 = 1_024;

/// Soft cap on one account's share of affinity-eligible selections
/// for a provider+model: halfway between fair share (1/n) and 100%.
/// Cache warmth keeps winning below the cap; repeated identical
/// system prompts cannot pin one account forever.
pub fn affinity_cap_share(eligible: usize) -> f64 {
    if eligible <= 1 {
        return 1.0;
    }
    (1.0 + 1.0 / eligible as f64) / 2.0
}

/// How accounts are picked from the eligible pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionMode {
    /// Scored: affinity + headroom + load + latency + error + cost.
    #[default]
    Smart,
    /// Pre-smart behaviour: most headroom, then least recently used.
    Headroom,
    /// Plain rotation through the pool in declared order.
    RoundRobin,
}

impl SelectionMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "smart" => Some(Self::Smart),
            "headroom" => Some(Self::Headroom),
            "round-robin" | "roundrobin" | "rr" => Some(Self::RoundRobin),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Smart => "smart",
            Self::Headroom => "headroom",
            Self::RoundRobin => "round-robin",
        }
    }
}

/// Provider ids are registry/connection ids (`anthropic`,
/// `openai-compatible-<name>`, …): a conservative charset keeps a typo'd
/// or hostile id from becoming a stored override that can never match —
/// or worse, aliases another provider's state keys.
pub fn valid_provider_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Operator-tunable selection knobs (dashboard settings group `selection`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectionConfig {
    pub mode: SelectionMode,
    /// How long a conversation pin stays warm. Aligned to provider prompt
    /// cache lifetimes (minutes to an hour); 0 disables affinity.
    pub affinity_ttl_seconds: u64,
    /// Pinned account headroom (0..=1) below which affinity is ignored and
    /// the conversation moves before the key 429s.
    pub break_headroom_threshold: f64,
    /// Extra score margin a challenger needs over the pinned account.
    pub hysteresis: f64,
    /// connection_id -> cache group label. Accounts sharing a group label
    /// are treated as one org for cache warmth (same-org keys share the
    /// provider-side cache). Unlisted accounts are their own group.
    pub cache_groups: HashMap<String, String>,
    /// provider_id -> selection mode override for that provider's
    /// accounts. Absent = inherit the gateway-wide `mode`. Set/cleared
    /// via `PUT /v1/providers/{id}/selection`; persisted with the rest
    /// of the `selection` settings group (so it rides in settings
    /// backup). Affinity pins/cache groups and the hard filters are
    /// unchanged — only which scoring rule picks among the eligible
    /// accounts of that provider. A combo step's account pin still wins
    /// (it narrows the pool before selection runs).
    #[serde(default)]
    pub provider_modes: HashMap<String, SelectionMode>,
}

impl Default for SelectionConfig {
    fn default() -> Self {
        Self {
            mode: SelectionMode::Smart,
            affinity_ttl_seconds: 1_800,
            break_headroom_threshold: 0.05,
            hysteresis: 0.35,
            cache_groups: HashMap::new(),
            provider_modes: HashMap::new(),
        }
    }
}

impl SelectionConfig {
    pub fn validate(&self) -> Vec<String> {
        let mut errors = Vec::new();
        if self.affinity_ttl_seconds > 86_400 {
            errors.push("selection.affinity_ttl_seconds: must be at most 86400".into());
        }
        if !(0.0..=1.0).contains(&self.break_headroom_threshold) {
            errors.push("selection.break_headroom_threshold: must be between 0.0 and 1.0".into());
        }
        if !(0.0..=5.0).contains(&self.hysteresis) {
            errors.push("selection.hysteresis: must be between 0.0 and 5.0".into());
        }
        if self.cache_groups.len() > 4096 {
            errors.push("selection.cache_groups: at most 4096 entries".into());
        }
        for (id, group) in &self.cache_groups {
            if id.trim().is_empty() || group.trim().is_empty() || group.len() > 128 {
                errors.push("selection.cache_groups: ids and labels must be non-empty, labels at most 128 chars".into());
                break;
            }
        }
        if self.provider_modes.len() > 4096 {
            errors.push("selection.provider_modes: at most 4096 entries".into());
        }
        for id in self.provider_modes.keys() {
            if !valid_provider_id(id) {
                errors.push(
                    "selection.provider_modes: provider ids must be 1-128 chars of [A-Za-z0-9._-]"
                        .into(),
                );
                break;
            }
        }
        errors
    }

    /// The per-provider override, if one is set.
    pub fn provider_mode(&self, provider: &str) -> Option<SelectionMode> {
        self.provider_modes.get(provider).copied()
    }

    /// The mode actually in force for `provider`: its override when
    /// set, else the gateway-wide mode.
    pub fn mode_for(&self, provider: &str) -> SelectionMode {
        self.provider_mode(provider).unwrap_or(self.mode)
    }

    fn group_of<'a>(&'a self, account_key: &'a str) -> &'a str {
        self.cache_groups
            .get(account_key)
            .map(String::as_str)
            .unwrap_or(account_key)
    }
}

/// Why an account was chosen; recorded in request log/history + stats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionReason {
    /// Pinned account kept (cache warm).
    AffinityHit,
    /// Same cache group as the pin (org-shared cache warm).
    AffinityGroup,
    /// New conversation assigned by weighted rendezvous spread.
    NewConversation,
    /// Pin existed but headroom/load clearly beat it, or pin account was
    /// hard-filtered; conversation moved (cold ingest).
    AffinityBroken,
    /// Tiny/one-shot request: affinity deliberately not applied.
    Spread,
    /// Pin existed but its account hit the affinity soft cap; the
    /// conversation moved so one account cannot take 100%.
    AffinityCapped,
    /// Legacy headroom mode.
    Headroom,
    /// Legacy round-robin mode.
    RoundRobin,
    /// Only one eligible account.
    OnlyAccount,
    /// Combo step pinned this connection (`connection_id` on the step);
    /// smart selection was not consulted for the step.
    StepPinned,
    /// Combo step restricted dispatch to an account subset
    /// (`allowed_connection_ids`); smart selection chose within it.
    StepSubset,
}

impl SelectionReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AffinityHit => "affinity-hit",
            Self::AffinityGroup => "affinity-group",
            Self::NewConversation => "new-conversation",
            Self::AffinityBroken => "affinity-broken",
            Self::Spread => "spread",
            Self::AffinityCapped => "affinity-capped",
            Self::Headroom => "headroom",
            Self::RoundRobin => "round-robin",
            Self::OnlyAccount => "only-account",
            Self::StepPinned => "step-pinned",
            Self::StepSubset => "step-subset",
        }
    }
}

/// Identity of one conversation for affinity purposes. Hash only.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AffinityKey(pub String);

fn hash_hex(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hex16(&hasher.finalize())
}

fn hex16(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(32);
    for byte in &digest[..16] {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xF) as usize] as char);
    }
    out
}

/// Derive the affinity key + estimated cacheable-prefix tokens for a request.
///
/// Identity precedence: explicit session id (header) > `prompt_cache_key` >
/// body `user`/`metadata.user_id` combined with the stable prefix hash >
/// stable prefix hash alone. The stable prefix is system + tools + the
/// first two messages: identical across turns of one conversation, distinct
/// across conversations sharing a system prompt only when early turns differ.
/// `est_prefix_tokens` approximates everything except the final message —
/// the part a warm cache would serve.
pub fn affinity_for_request(
    session_id: Option<&str>,
    body: &Value,
    est_prompt_tokens: u64,
) -> (AffinityKey, u64) {
    let explicit = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            body.get("prompt_cache_key")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let key = match explicit {
        // An explicit session/cache key IS the conversation identity.
        // Mixing in the prefix hash meant a dynamic system prompt (date,
        // cwd, git status — all common in agent harnesses) or a tool-set
        // change orphaned the pin every turn despite the client naming
        // the session. Pin scope already includes provider+model.
        Some(id) => hash_hex(&[b"session", id.as_bytes()]),
        None => {
            let prefix_hash = stable_prefix_hash(body);
            let user = body
                .get("user")
                .and_then(Value::as_str)
                .or_else(|| body.pointer("/metadata/user_id").and_then(Value::as_str))
                .unwrap_or("");
            hash_hex(&[b"prefix", user.as_bytes(), prefix_hash.as_bytes()])
        }
    };
    let last_tokens = last_message_tokens(body);
    let est_prefix = est_prompt_tokens.saturating_sub(last_tokens);
    (AffinityKey(key), est_prefix)
}

/// Hash the stable prefix: each component's JSON spelling appended to one
/// reusable buffer, hashed once. The old path built a String per
/// component and copied them into a Vec; streaming into the hasher
/// through a `Write` sink was measured slower (serde_json's writer emits
/// many small fragments). Buffer-append keeps the fast Vec serializer and
/// the original hash values, so existing pins stay valid.
fn stable_prefix_hash(body: &Value) -> String {
    let mut out: Vec<u8> = Vec::with_capacity(16 * 1024);
    if let Some(system) = body.get("system") {
        let _ = serde_json::to_writer(&mut out, system);
    }
    if let Some(tools) = body.get("tools") {
        let _ = serde_json::to_writer(&mut out, tools);
    }
    if let Some(instructions) = body.get("instructions") {
        let _ = serde_json::to_writer(&mut out, instructions);
    }
    // OpenAI/Claude messages, Gemini contents, Responses input.
    for field in ["messages", "contents", "input"] {
        if let Some(items) = body.get(field).and_then(Value::as_array) {
            // System/developer turns + first user turn: stable across the
            // conversation's life. Later turns grow the prefix but the head
            // identifies the conversation.
            for item in items {
                let role = item.get("role").and_then(Value::as_str).unwrap_or("");
                let _ = serde_json::to_writer(&mut out, item);
                if role != "system" && role != "developer" {
                    break;
                }
            }
            break;
        }
    }
    if out.is_empty() {
        // Legacy completions prompt / unknown shape: hash a bounded head.
        if let Some(prompt) = body.get("prompt").and_then(Value::as_str) {
            out.extend_from_slice(&prompt.as_bytes()[..prompt.len().min(4096)]);
        }
    }
    hash_hex(&[&out])
}

fn last_message_tokens(body: &Value) -> u64 {
    /// Counts serialized bytes without materialising them.
    struct Counter(u64);
    impl std::io::Write for Counter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0 += data.len() as u64;
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    for field in ["messages", "contents", "input"] {
        if let Some(items) = body.get(field).and_then(Value::as_array) {
            if let Some(last) = items.last() {
                let mut counter = Counter(0);
                let _ = serde_json::to_writer(&mut counter, last);
                return counter.0 / 4;
            }
        }
    }
    0
}

/// Affinity bonus scale: negligible under ~1k prefix tokens, saturating
/// around 64k+. Log scale because cache value is proportional to tokens
/// saved while headroom is a fraction.
pub fn affinity_bonus(est_prefix_tokens: u64) -> f64 {
    if est_prefix_tokens < AFFINITY_MIN_PREFIX_TOKENS {
        return 0.0;
    }
    ((est_prefix_tokens as f64 / 1_024.0).log2()).clamp(0.0, 6.0) * 0.55
}

/// Signals for one eligible account at selection time.
#[derive(Debug, Clone)]
pub struct AccountSignals {
    /// Stable account identity (quota key / connection id).
    pub account_key: String,
    /// Learned+user-limit headroom 0..=1 (1 = empty windows).
    pub headroom: f64,
    pub inflight: i64,
    pub last_used_ms: u64,
    /// Relative unit cost (0 local .. 2 premium), tiebreak only.
    pub cost: u64,
    /// Declared pool position, final tiebreak.
    pub index: usize,
    /// Operator-set priority within the provider (1 = preferred), present
    /// only after an explicit reorder. `None` earns no bonus, so a pool
    /// nobody reordered selects exactly as it did before priorities.
    pub priority: Option<u32>,
}

/// Score bonus for an operator-set priority: 0.30 for #1, halving-ish
/// down the list (0.15, 0.10, …). Bounded well under one in-flight request
/// (0.35) and ~5 points of headroom between neighbours, so priority breaks
/// near-ties toward the operator's preferred account without overriding
/// quota, load, or cache affinity — it is a preference, not strict
/// failover. Hard filters run before scoring and always win.
pub fn priority_bonus(priority: Option<u32>) -> f64 {
    match priority {
        Some(p) if p >= 1 => 0.30 / p as f64,
        _ => 0.0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Warmth {
    Same,
    Group,
    Cold,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Pin {
    provider: String,
    model: String,
    account_key: String,
    group: String,
    est_prefix_tokens: u64,
    created_ms: u64,
    last_seen_ms: u64,
    hits: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AccountStats {
    ewma_latency_ms: f64,
    ewma_error_rate: f64,
    samples: u64,
    #[serde(default)]
    last_outcome_ms: u64,
}

/// Prior a fresh account's EWMA starts from. The first sample is evidence,
/// not a verdict: with alpha 1.0 one failure (or one slow success) exiled
/// the account behind its sibling forever, since it was never picked again
/// to earn a second sample.
const EWMA_PRIOR_LATENCY_MS: f64 = 500.0;
const EWMA_ALPHA: f64 = 0.2;
/// EWMA evidence half-life: a verdict from an hour ago must not outweigh
/// the account's current health, and decay is what lets an exiled account
/// be retried without a restart.
const EWMA_HALF_LIFE_MS: f64 = 600_000.0;

fn ewma_decay(age_ms: u64) -> f64 {
    0.5_f64.powf(age_ms as f64 / EWMA_HALF_LIFE_MS)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct SelectionStats {
    selections: u64,
    affinity_hits: u64,
    affinity_group_hits: u64,
    new_conversations: u64,
    affinity_broken: u64,
    #[serde(default)]
    affinity_capped: u64,
    #[serde(default)]
    combo_selections: u64,
    #[serde(default)]
    combo_affinity_hits: u64,
    #[serde(default)]
    combo_affinity_capped: u64,
    #[serde(default)]
    combo_affinity_broken: u64,
    spreads: u64,
    cold_ingest_tokens: u64,
    est_cache_saved_tokens: u64,
    reason_counts: HashMap<String, u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct Persisted {
    pins: HashMap<String, Pin>,
    #[serde(default)]
    stats: SelectionStats,
}

#[derive(Default)]
struct Inner {
    pins: HashMap<String, Pin>,
    account_stats: HashMap<String, AccountStats>,
    /// provider|model -> (affinity-eligible selections, per-account
    /// affinity wins) in the current soft-cap window. In-memory only;
    /// halved at 100 selections so the cap tracks recent share.
    affinity_window: HashMap<String, (u64, HashMap<String, u64>)>,
    /// provider|model|account EWMA for combo ordering: account EWMA
    /// alone cannot tell two models on one account apart.
    model_account_stats: HashMap<String, AccountStats>,
    stats: SelectionStats,
    dirty: bool,
    last_save_ms: u64,
    save_seq: u64,
}

/// One combo candidate as affinity may judge it: spendable means
/// lane truth has a serviceable lane for it now. Affinity never
/// pins the rest.
#[derive(Clone, Debug)]
pub struct ComboAffinityCandidate {
    /// Candidate identity (provider+model+restriction): exact
    /// duplicates count once toward eligibility and cap share.
    pub candidate_id: String,
    pub provider: String,
    pub model: String,
    pub spendable: bool,
    /// Quota keys of serviceable lanes only — a blocked pinned
    /// account beside a serviceable sibling is not pin-eligible.
    pub account_keys: Vec<String>,
}

/// Affinity pins + per-account EWMA + selection stats, persisted bounded.
pub struct SelectionStore {
    inner: Mutex<Inner>,
    path: Option<PathBuf>,
    /// Highest snapshot sequence durably written (see `finish_save`).
    written_seq: Mutex<u64>,
}

impl Default for SelectionStore {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SelectionStore {
    pub fn new(data_dir: Option<&Path>) -> Self {
        let path = data_dir.map(|dir| dir.join(FILE_NAME));
        let mut inner = Inner::default();
        if let Some(path) = &path {
            if let Ok(text) = crate::read_regular_file_to_string(path) {
                match serde_json::from_str::<Persisted>(&text) {
                    Ok(persisted) => {
                        // The bound must hold for state read from
                        // disk too, not only for inserts: an old or
                        // hand-edited file must not resurrect an
                        // unbounded pin map (memory + re-save size).
                        let mut pins = persisted.pins;
                        pins.retain(|_, pin| {
                            pin.provider.len() <= 256
                                && pin.model.len() <= 512
                                && pin.account_key.len() <= 512
                                && pin.group.len() <= 512
                        });
                        if pins.len() > MAX_PINS {
                            let mut by_age: Vec<(u64, String)> = pins
                                .iter()
                                .map(|(k, pin)| (pin.last_seen_ms, k.clone()))
                                .collect();
                            by_age.sort_unstable();
                            let excess = pins.len() - MAX_PINS;
                            for (_, victim) in by_age.into_iter().take(excess) {
                                pins.remove(&victim);
                            }
                            inner.dirty = true;
                        }
                        inner.pins = pins;
                        inner.stats = persisted.stats;
                    }
                    Err(error) => {
                        let quarantine = path.with_extension(format!(
                            "json.corrupt-{}",
                            crate::router::quota::now_ms()
                        ));
                        let _ = std::fs::rename(path, &quarantine);
                        tracing::warn!(%error, quarantined = %quarantine.display(),
                            "selection affinity state corrupt; quarantined, starting fresh");
                    }
                }
            }
        }
        Self {
            inner: Mutex::new(inner),
            path,
            written_seq: Mutex::new(0),
        }
    }

    pub fn reload(&self, data_dir: &std::path::Path) {
        let fresh = Self::new(Some(data_dir));
        let mut written = self.written_seq.lock().unwrap_or_else(|e| e.into_inner());
        let mut inner = self.lock();
        let mut fresh_inner = fresh.lock();
        // Invalidate every snapshot taken before the reload: an
        // in-flight finish_save holding a pre-restore snapshot must
        // find its seq already written and drop it, not land it
        // over the restored file. (Resetting save_seq to the old
        // written value let the next save reuse the in-flight seq,
        // so whichever landed second won.)
        let invalidated = (*written).max(inner.save_seq);
        *written = invalidated;
        fresh_inner.save_seq = invalidated;
        fresh_inner.dirty = false;
        *inner = std::mem::take(&mut fresh_inner);
        drop(inner);
        drop(written);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Snapshot for persistence, taken under the inner lock; the
    /// caller drops the lock and hands the snapshot to `finish_save`
    /// so the fsync never runs under the state mutex.
    fn maybe_save(
        &self,
        inner: &mut Inner,
        now_ms: u64,
        force: bool,
    ) -> Option<(u64, PathBuf, Persisted)> {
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
        // Clone the snapshot under the lock; serialize it in
        // finish_save, outside. Serializing up to MAX_PINS pins to
        // JSON under the selection lock stalled every concurrent
        // selection behind a ~350 KB encode every throttle window.
        let persisted = Persisted {
            pins: inner.pins.clone(),
            stats: inner.stats.clone(),
        };
        inner.dirty = false;
        inner.last_save_ms = now_ms;
        inner.save_seq += 1;
        Some((inner.save_seq, path.clone(), persisted))
    }

    /// Write a snapshot taken by `maybe_save`, outside the inner lock:
    /// fsync under the state mutex stalled every concurrent selection /
    /// pacing decision behind disk latency. Writes are sequenced so an
    /// older snapshot can never land after a newer one; a failed write
    /// re-marks the state dirty for the next save.
    fn finish_save(&self, pending: Option<(u64, PathBuf, Persisted)>, force: bool) {
        let Some((seq, path, persisted)) = pending else {
            return;
        };
        let Ok(text) = serde_json::to_string(&persisted) else {
            self.lock().dirty = true;
            return;
        };
        // A restore + reload owns the file. Debounced saves skip
        // (staying dirty so the next save snapshots the reloaded
        // state); a force flush must not silently no-op behind a
        // gate another thread happens to hold, so it blocks on the
        // gate instead. The gate is taken before written_seq: a
        // reload that lands while a flush waits invalidates this
        // snapshot's seq, and the check below then drops it rather
        // than landing a pre-restore snapshot over the restored
        // file. (Written-first would deadlock against the restore
        // handler's gate -> reload -> written order.)
        let _writer_gate = if force {
            crate::server::backup::restore_writer_gate()
        } else {
            match crate::server::backup::try_restore_writer_gate() {
                Some(guard) => guard,
                None => {
                    self.lock().dirty = true;
                    return;
                }
            }
        };
        let mut written = self.written_seq.lock().unwrap_or_else(|e| e.into_inner());
        if seq <= *written {
            return;
        }
        if crate::write_secret_file(&path, &text).is_ok() {
            *written = seq;
        } else {
            drop(written);
            self.lock().dirty = true;
        }
    }

    pub fn flush(&self, now_ms: u64) {
        let mut inner = self.lock();
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, true);

        drop(inner);

        self.finish_save(pending, true);
    }

    fn pin_key(provider: &str, model: &str, key: &AffinityKey) -> String {
        format!("{provider}\u{1f}{model}\u{1f}{}", key.0)
    }

    /// Live pin for this conversation, expiring stale entries on read.
    fn live_pin(
        inner: &mut Inner,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Option<Pin> {
        if ttl_ms == 0 {
            return None;
        }
        let pin_key = Self::pin_key(provider, model, key);
        let expired = inner
            .pins
            .get(&pin_key)
            .is_some_and(|pin| now_ms.saturating_sub(pin.last_seen_ms) > ttl_ms);
        if expired {
            inner.pins.remove(&pin_key);
            inner.dirty = true;
            return None;
        }
        inner.pins.get(&pin_key).cloned()
    }

    /// Record that `account_key` served this conversation. Creates or
    /// moves the pin; a move counts the cold ingest. `warm` says the
    /// serving account already held the cache (same account/group), so no
    /// cold cost is charged.
    #[allow(clippy::too_many_arguments)]
    pub fn record_served(
        &self,
        config: &SelectionConfig,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        account_key: &str,
        est_prefix_tokens: u64,
        reported_cache_read_tokens: u64,
        now_ms: u64,
    ) {
        self.record_served_inner(
            config,
            None,
            true,
            false,
            provider,
            model,
            key,
            account_key,
            est_prefix_tokens,
            reported_cache_read_tokens,
            now_ms,
        );
    }

    /// Serve credit from dispatch: pin move plus the cap windows
    /// ordering/selection only read. `pool_eligible` = at least two
    /// accounts could have served (a single-account pool must not
    /// bank cap share against a sibling added later);
    /// `combo_eligible` = at least two combo candidates were in
    /// play, for the same reason.
    #[allow(clippy::too_many_arguments)]
    pub fn record_served_for_combo(
        &self,
        config: &SelectionConfig,
        combo_name: Option<&str>,
        pool_eligible: bool,
        combo_eligible: bool,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        account_key: &str,
        est_prefix_tokens: u64,
        reported_cache_read_tokens: u64,
        now_ms: u64,
    ) {
        self.record_served_inner(
            config,
            combo_name,
            pool_eligible,
            combo_eligible,
            provider,
            model,
            key,
            account_key,
            est_prefix_tokens,
            reported_cache_read_tokens,
            now_ms,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn record_served_inner(
        &self,
        config: &SelectionConfig,
        combo_name: Option<&str>,
        pool_eligible: bool,
        combo_eligible: bool,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        account_key: &str,
        est_prefix_tokens: u64,
        reported_cache_read_tokens: u64,
        now_ms: u64,
    ) {
        if config.affinity_ttl_seconds == 0 {
            return;
        }
        if est_prefix_tokens < AFFINITY_MIN_PREFIX_TOKENS {
            // No cache worth pinning: identical tiny prompts spread
            // instead of herding, and no savings are fabricated.
            return;
        }
        let mut inner = self.lock();
        let pin_key = Self::pin_key(provider, model, key);
        let group = config.group_of(account_key).to_string();
        // An expired pin is a cold cache, however it is served now:
        // counting it warm inflated hit/savings stats and revived pins
        // the TTL had already retired.
        let ttl_ms = config.affinity_ttl_seconds.saturating_mul(1_000);
        let expired = inner
            .pins
            .get(&pin_key)
            .is_some_and(|pin| now_ms.saturating_sub(pin.last_seen_ms) > ttl_ms);
        if expired {
            inner.pins.remove(&pin_key);
        }
        let existing_warm = inner
            .pins
            .get(&pin_key)
            .map(|pin| pin.account_key == account_key || pin.group == group);
        let existing_same_account = inner
            .pins
            .get(&pin_key)
            .is_some_and(|pin| pin.account_key == account_key);
        match existing_warm {
            Some(warm) => {
                if !warm {
                    inner.stats.cold_ingest_tokens = inner
                        .stats
                        .cold_ingest_tokens
                        .saturating_add(est_prefix_tokens);
                } else {
                    // Savings only from cache reads the upstream
                    // actually reported: crediting the full prefix
                    // on every warm serve fabricated savings on
                    // providers with no cache at all.
                    let reported = reported_cache_read_tokens.min(est_prefix_tokens);
                    inner.stats.est_cache_saved_tokens = inner
                        .stats
                        .est_cache_saved_tokens
                        .saturating_add((reported as f64 * CACHE_READ_DISCOUNT) as u64);
                }
                let pin = inner.pins.get_mut(&pin_key).unwrap();
                if warm {
                    pin.hits += 1;
                }
                pin.account_key = account_key.to_string();
                pin.group = group;
                pin.est_prefix_tokens = pin.est_prefix_tokens.max(est_prefix_tokens);
                pin.last_seen_ms = now_ms;
            }
            None => {
                if inner.pins.len() >= MAX_PINS {
                    // Oldest-first batch eviction (LRU by last_seen;
                    // TTL expiry is handled on read/record). One
                    // sorted pass frees EVICT_BATCH slots.
                    let mut by_age: Vec<(u64, String)> = inner
                        .pins
                        .iter()
                        .map(|(k, pin)| (pin.last_seen_ms, k.clone()))
                        .collect();
                    by_age.sort_unstable();
                    for (_, victim) in by_age.into_iter().take(EVICT_BATCH) {
                        inner.pins.remove(&victim);
                    }
                }
                inner.pins.insert(
                    pin_key,
                    Pin {
                        provider: provider.to_string(),
                        model: model.to_string(),
                        account_key: account_key.to_string(),
                        group,
                        est_prefix_tokens,
                        created_ms: now_ms,
                        last_seen_ms: now_ms,
                        hits: 0,
                    },
                );
            }
        }
        // Cap-window credit lands here, on serve — the only place
        // that knows the account actually answered. Ordering and
        // selection read these windows and never write them.
        fn credit_window(inner: &mut Inner, window_key: String, win_key: String) {
            if inner.affinity_window.len() >= MAX_ACCOUNT_STATS
                && !inner.affinity_window.contains_key(&window_key)
            {
                inner.affinity_window.clear();
            }
            let entry = inner.affinity_window.entry(window_key).or_default();
            if entry.0 >= 100 {
                entry.0 /= 2;
                for wins in entry.1.values_mut() {
                    *wins /= 2;
                }
            }
            entry.0 += 1;
            *entry.1.entry(win_key).or_default() += 1;
        }
        if pool_eligible {
            match existing_warm {
                Some(true) if existing_same_account => inner.stats.affinity_hits += 1,
                Some(true) => inner.stats.affinity_group_hits += 1,
                Some(false) => inner.stats.affinity_broken += 1,
                None => inner.stats.new_conversations += 1,
            }
            credit_window(
                &mut inner,
                format!("{provider}\u{1f}{model}\u{1f}{}", key.0),
                account_key.to_string(),
            );
        }
        if combo_eligible {
            if let Some(combo_name) = combo_name.filter(|name| !name.is_empty()) {
                if existing_warm == Some(true) {
                    inner.stats.combo_affinity_hits += 1;
                }
                credit_window(
                    &mut inner,
                    format!("combo\u{1f}{combo_name}\u{1f}{}", key.0),
                    format!("{provider}\u{1f}{model}\u{1f}{account_key}"),
                );
            }
        }
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, false);

        drop(inner);

        self.finish_save(pending, false);
    }

    /// EWMA latency/error per account, fed from dispatch outcomes.
    pub fn record_outcome(&self, account_key: &str, latency_ms: u64, success: bool) {
        self.record_outcome_at(
            account_key,
            latency_ms,
            success,
            crate::router::quota::now_ms(),
        );
    }

    pub fn record_outcome_for_model(
        &self,
        provider: &str,
        model: &str,
        account_key: &str,
        latency_ms: u64,
        success: bool,
    ) {
        self.record_outcome(account_key, latency_ms, success);
        let now_ms = crate::router::quota::now_ms();
        let mut inner = self.lock();
        if inner.model_account_stats.len() >= MAX_ACCOUNT_STATS * 4 {
            inner
                .model_account_stats
                .retain(|_, stats| now_ms.saturating_sub(stats.last_outcome_ms) < 86_400_000);
        }
        let key = format!("{provider}\u{1f}{model}\u{1f}{account_key}");
        let stats = inner.model_account_stats.entry(key).or_default();
        if stats.samples == 0 {
            stats.ewma_latency_ms = EWMA_PRIOR_LATENCY_MS;
            stats.ewma_error_rate = 0.0;
        } else if stats.last_outcome_ms > 0 {
            let decay = ewma_decay(now_ms.saturating_sub(stats.last_outcome_ms));
            stats.ewma_error_rate *= decay;
            stats.ewma_latency_ms =
                EWMA_PRIOR_LATENCY_MS + (stats.ewma_latency_ms - EWMA_PRIOR_LATENCY_MS) * decay;
        }
        stats.ewma_latency_ms += EWMA_ALPHA * (latency_ms as f64 - stats.ewma_latency_ms);
        let error = if success { 0.0 } else { 1.0 };
        stats.ewma_error_rate += EWMA_ALPHA * (error - stats.ewma_error_rate);
        stats.samples += 1;
        stats.last_outcome_ms = now_ms;
    }

    pub fn ewma_latency_for_model_ms(
        &self,
        provider: &str,
        model: &str,
        account_key: &str,
        now_ms: u64,
    ) -> Option<f64> {
        let inner = self.lock();
        let key = format!("{provider}\u{1f}{model}\u{1f}{account_key}");
        let stats = inner.model_account_stats.get(&key)?;
        if stats.samples == 0 {
            return None;
        }
        let decay = if stats.last_outcome_ms > 0 {
            ewma_decay(now_ms.saturating_sub(stats.last_outcome_ms))
        } else {
            1.0
        };
        Some(EWMA_PRIOR_LATENCY_MS + (stats.ewma_latency_ms - EWMA_PRIOR_LATENCY_MS) * decay)
    }

    pub fn record_outcome_at(
        &self,
        account_key: &str,
        latency_ms: u64,
        success: bool,
        now_ms: u64,
    ) {
        let mut inner = self.lock();
        if inner.account_stats.len() >= MAX_ACCOUNT_STATS
            && !inner.account_stats.contains_key(account_key)
        {
            // Batch eviction, least-recently-seen first: same
            // amortization as pins, and recency is the right LRU
            // key (a high-sample account idle for months is staler
            // evidence than a fresh one-sample account).
            let mut by_age: Vec<(u64, String)> = inner
                .account_stats
                .iter()
                .map(|(k, s)| (s.last_outcome_ms, k.clone()))
                .collect();
            by_age.sort_unstable();
            for (_, victim) in by_age.into_iter().take(EVICT_BATCH) {
                inner.account_stats.remove(&victim);
            }
        }
        let stats = inner
            .account_stats
            .entry(account_key.to_string())
            .or_default();
        if stats.samples == 0 {
            stats.ewma_latency_ms = EWMA_PRIOR_LATENCY_MS;
            stats.ewma_error_rate = 0.0;
        } else if stats.last_outcome_ms > 0 {
            // Decay stale evidence toward the prior before folding the new
            // sample in, so recovery after a long exile is not diluted by
            // ancient history.
            let decay = ewma_decay(now_ms.saturating_sub(stats.last_outcome_ms));
            stats.ewma_error_rate *= decay;
            stats.ewma_latency_ms =
                EWMA_PRIOR_LATENCY_MS + (stats.ewma_latency_ms - EWMA_PRIOR_LATENCY_MS) * decay;
        }
        stats.ewma_latency_ms += EWMA_ALPHA * (latency_ms as f64 - stats.ewma_latency_ms);
        let error = if success { 0.0 } else { 1.0 };
        stats.ewma_error_rate += EWMA_ALPHA * (error - stats.ewma_error_rate);
        stats.samples += 1;
        stats.last_outcome_ms = now_ms;
    }

    /// Pick one account from the eligible pool. Hard filters already ran;
    /// every entry here may serve. Returns (index into `accounts`, reason).
    #[allow(clippy::too_many_arguments)]
    pub fn select(
        &self,
        config: &SelectionConfig,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        est_prefix_tokens: u64,
        accounts: &[AccountSignals],
        rotation_offset: usize,
        now_ms: u64,
    ) -> (usize, SelectionReason) {
        debug_assert!(!accounts.is_empty());
        if accounts.len() == 1 {
            self.note_reason(SelectionReason::OnlyAccount, now_ms);
            return (0, SelectionReason::OnlyAccount);
        }
        // Per-provider override wins over the gateway-wide mode for this
        // provider's accounts; hard filters already ran, and a combo
        // step pin already narrowed the pool to its one account.
        let (index, reason) = match config.mode_for(provider) {
            SelectionMode::RoundRobin => {
                let start = rotation_offset % accounts.len();
                let index = accounts
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, a)| (a.index + accounts.len() - start) % accounts.len())
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                (index, SelectionReason::RoundRobin)
            }
            SelectionMode::Headroom => {
                let index = accounts
                    .iter()
                    .enumerate()
                    .max_by(|(_, a), (_, b)| {
                        a.headroom
                            .partial_cmp(&b.headroom)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(b.last_used_ms.cmp(&a.last_used_ms))
                            .then(b.index.cmp(&a.index))
                    })
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                (index, SelectionReason::Headroom)
            }
            SelectionMode::Smart => self.select_smart(
                config,
                provider,
                model,
                key,
                est_prefix_tokens,
                accounts,
                now_ms,
            ),
        };
        self.note_reason(reason, now_ms);
        (index, reason)
    }

    fn note_reason(&self, reason: SelectionReason, now_ms: u64) {
        let mut inner = self.lock();
        inner.stats.selections += 1;
        *inner
            .stats
            .reason_counts
            .entry(reason.as_str().to_string())
            .or_default() += 1;
        // Hit/group/broken/new are serve verdicts, credited in
        // record_served_inner; selection only counts the decision
        // (and cap firings, which are decisions by construction).
        if reason == SelectionReason::AffinityCapped {
            inner.stats.affinity_capped += 1;
        }
        if reason == SelectionReason::Spread {
            inner.stats.spreads += 1;
        }
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, false);

        drop(inner);

        self.finish_save(pending, false);
    }

    #[allow(clippy::too_many_arguments)]
    fn select_smart(
        &self,
        config: &SelectionConfig,
        provider: &str,
        model: &str,
        key: &AffinityKey,
        est_prefix_tokens: u64,
        accounts: &[AccountSignals],
        now_ms: u64,
    ) -> (usize, SelectionReason) {
        let ttl_ms = config.affinity_ttl_seconds.saturating_mul(1_000);
        let (pin, account_stats, selections) = {
            let mut inner = self.lock();
            let selections = inner.stats.selections;
            let pin = Self::live_pin(&mut inner, provider, model, key, ttl_ms, now_ms);
            let stats: HashMap<String, AccountStats> = accounts
                .iter()
                .filter_map(|a| {
                    inner
                        .account_stats
                        .get(&a.account_key)
                        .map(|s| (a.account_key.clone(), s.clone()))
                })
                .collect();
            (pin, stats, selections)
        };
        let bonus = affinity_bonus(est_prefix_tokens);
        let warmth = |account: &AccountSignals| -> Warmth {
            match &pin {
                None => Warmth::Cold,
                Some(pin) if pin.account_key == account.account_key => Warmth::Same,
                Some(pin) if pin.group == config.group_of(&account.account_key) => Warmth::Group,
                Some(_) => Warmth::Cold,
            }
        };
        // Quota survival beats cache: a pinned account about to run dry
        // loses its bonus entirely so the conversation moves *before* 429.
        let pin_critical = pin.as_ref().is_some_and(|pin| {
            accounts
                .iter()
                .find(|a| a.account_key == pin.account_key)
                .is_some_and(|a| a.headroom < config.break_headroom_threshold)
        });
        let score = |account: &AccountSignals| -> f64 {
            let mut score = account.headroom.clamp(0.0, 1.0) * 3.0;
            score -= (account.inflight.max(0) as f64) * 0.35;
            match account_stats.get(&account.account_key) {
                Some(stats) if stats.samples > 0 => {
                    let decay = if stats.last_outcome_ms > 0 {
                        ewma_decay(now_ms.saturating_sub(stats.last_outcome_ms))
                    } else {
                        1.0
                    };
                    let latency = EWMA_PRIOR_LATENCY_MS
                        + (stats.ewma_latency_ms - EWMA_PRIOR_LATENCY_MS) * decay;
                    // 0 at <=200ms, -1 at ~3.2s, capped. Confidence-scaled:
                    // one sample is weak evidence, so its penalty is a
                    // quarter of the full verdict (samples/(samples+3));
                    // unscaled, one slow first sample exiled the account
                    // behind a fresh sibling for every later draw.
                    let confidence = stats.samples as f64 / (stats.samples as f64 + 3.0);
                    score -=
                        ((latency.max(1.0) / 200.0).log2() * 0.25).clamp(0.0, 1.0) * confidence;
                    // A failure is stronger evidence than a latency
                    // sample: scale it by sqrt(confidence) so one
                    // first-sample failure still loses to a proven
                    // sibling, without exiling the account.
                    score -=
                        (stats.ewma_error_rate * decay).clamp(0.0, 1.0) * 1.5 * confidence.sqrt();
                    // Exploration floor: an account with few samples keeps a
                    // small bonus so one bad first sample cannot starve it
                    // of the second sample that would rehabilitate it.
                    score += 0.25 / (stats.samples as f64 + 1.0);
                }
                _ => score += 0.25,
            }
            score -= account.cost as f64 * 0.05;
            score += priority_bonus(account.priority);
            match warmth(account) {
                // Quota-critical pinned account loses its own bonus, but a
                // same-org sibling still holds the shared cache warm and
                // must keep its group bonus — stripping both sent the
                // conversation cold when a warm sibling was available.
                Warmth::Same if !pin_critical && bonus > 0.0 => score += bonus + config.hysteresis,
                Warmth::Group if bonus > 0.0 => score += bonus * 0.9 + config.hysteresis * 0.5,
                _ => {}
            }
            if pin.is_none() && bonus > 0.0 {
                // Weighted rendezvous for conversations worth pinning:
                // deterministic per conversation, spread proportional to
                // headroom across the pool. Tiny one-shots skip it and
                // spread by headroom / least-recently-used instead.
                score += rendezvous(key, &account.account_key)
                    * (0.25 + account.headroom.clamp(0.0, 1.0));
            }
            score
        };
        let greedy = accounts
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| {
                score(a)
                    .partial_cmp(&score(b))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(b.last_used_ms.cmp(&a.last_used_ms))
                    .then(b.index.cmp(&a.index))
            })
            .map(|(i, _)| i)
            .unwrap_or(0);
        // Affinity soft cap: when the greedy winner is the pinned
        // account and its recent affinity-win share for this
        // provider+model is at/over the cap, move to the best cold
        // account instead. Below the cap the cache win is preserved.
        let cap_share = affinity_cap_share(accounts.len());
        let mut capped = false;
        // Cap window is credited on serve (record_served), never at
        // selection: a selected account that then fails upstream
        // must not spend cap share or count as an affinity win.
        // Denominator = affinity-eligible serves for this
        // conversation, not only greedy-warm wins.
        let greedy_warm = pin.is_some() && bonus > 0.0 && warmth(&accounts[greedy]) != Warmth::Cold;
        let index = if greedy_warm {
            // Cap window is per conversation identity, not per
            // provider+model: identical repeated prompts (one key)
            // herd and get capped/rotated, while distinct
            // conversations pinned to the same account by rendezvous
            // spread are not moved off their cache by each other's
            // turns.
            let window_key = format!("{provider}\u{1f}{model}\u{1f}{}", key.0);
            let (over_cap, window_wins) = {
                let inner = self.lock();
                let (total, wins_map) = inner
                    .affinity_window
                    .get(&window_key)
                    .map(|entry| (entry.0, entry.1.clone()))
                    .unwrap_or_default();
                let wins = wins_map
                    .get(&accounts[greedy].account_key)
                    .copied()
                    .unwrap_or(0);
                // Minimum sample before the cap can move a pin: 10
                // serves total. 10-per-account delayed the cap
                // past 30 identical requests (share 0.967 vs cap
                // 0.667, capped once in 60); a lone session still
                // keeps its first 10 turns warm.
                let over = total >= 10 && (wins as f64) >= cap_share * total as f64;
                (over, wins_map)
            };
            if over_cap {
                // Rotate capped selections across ALL cold accounts
                // (fewest window wins first): best-score-only moved
                // the herd to one sibling and never reached the
                // third account.
                let cold = accounts
                    .iter()
                    .enumerate()
                    .filter(|(i, a)| {
                        *i != greedy
                            && warmth(a) == Warmth::Cold
                            && a.headroom >= config.break_headroom_threshold
                    })
                    .min_by(|(_, a), (_, b)| {
                        let wins_a = window_wins.get(&a.account_key).copied().unwrap_or(0);
                        let wins_b = window_wins.get(&b.account_key).copied().unwrap_or(0);
                        wins_a
                            .cmp(&wins_b)
                            .then(
                                score(b)
                                    .partial_cmp(&score(a))
                                    .unwrap_or(std::cmp::Ordering::Equal),
                            )
                            .then(a.last_used_ms.cmp(&b.last_used_ms))
                            .then(a.index.cmp(&b.index))
                    })
                    .map(|(i, _)| i);
                match cold {
                    Some(cold) => {
                        capped = true;
                        // The moved-to account is credited when it
                        // actually serves, so rotation spreads on
                        // served share, not on ordering intent.
                        cold
                    }
                    None => greedy,
                }
            } else {
                greedy
            }
        } else if pin.is_none() && selections % 6 == 5 {
            // Epsilon exploration, deterministic 1-in-6: an unpinned
            // request periodically draws the least-sampled eligible
            // account instead of the greedy winner — for normal
            // (cache-sized) traffic too, not only tiny requests, or
            // one slow first sample exiles an account from all real
            // coding traffic. Pinned/quota-critical accounts exempt.
            accounts
                .iter()
                .enumerate()
                .filter(|(i, a)| *i != greedy && a.headroom >= config.break_headroom_threshold)
                .min_by_key(|(_, a)| {
                    (
                        account_stats
                            .get(&a.account_key)
                            .map(|s| s.samples)
                            .unwrap_or(0),
                        a.last_used_ms,
                        a.index,
                    )
                })
                .map(|(i, _)| i)
                .unwrap_or(greedy)
        } else {
            greedy
        };
        let reason = if capped {
            SelectionReason::AffinityCapped
        } else {
            match (&pin, warmth(&accounts[index])) {
                (Some(_), Warmth::Same) if bonus > 0.0 => SelectionReason::AffinityHit,
                (Some(_), Warmth::Group) if bonus > 0.0 => SelectionReason::AffinityGroup,
                (Some(_), _) if bonus > 0.0 => SelectionReason::AffinityBroken,
                _ if bonus == 0.0 => SelectionReason::Spread,
                (None, _) => SelectionReason::NewConversation,
                (Some(_), _) => SelectionReason::Spread,
            }
        };
        (index, reason)
    }

    pub fn ewma_latency_ms(&self, account_key: &str, now_ms: u64) -> Option<f64> {
        let inner = self.lock();
        let stats = inner.account_stats.get(account_key)?;
        if stats.samples == 0 {
            return None;
        }
        let decay = if stats.last_outcome_ms > 0 {
            ewma_decay(now_ms.saturating_sub(stats.last_outcome_ms))
        } else {
            1.0
        };
        Some(EWMA_PRIOR_LATENCY_MS + (stats.ewma_latency_ms - EWMA_PRIOR_LATENCY_MS) * decay)
    }

    pub fn combo_pin_index(
        &self,
        config: &SelectionConfig,
        combo_name: &str,
        key: &AffinityKey,
        est_prefix_tokens: u64,
        candidates: &[ComboAffinityCandidate],
        now_ms: u64,
    ) -> Option<usize> {
        let spendable = {
            let mut ids: Vec<&str> = Vec::new();
            for candidate in candidates.iter().filter(|c| c.spendable) {
                if !ids.contains(&candidate.candidate_id.as_str()) {
                    ids.push(candidate.candidate_id.as_str());
                }
            }
            ids.len()
        };
        if est_prefix_tokens < AFFINITY_MIN_PREFIX_TOKENS
            || spendable < 2
            || config.affinity_ttl_seconds == 0
        {
            return None;
        }
        let ttl_ms = config.affinity_ttl_seconds.saturating_mul(1_000);
        let mut inner = self.lock();
        inner.stats.combo_selections += 1;
        // Most recent live pin among spendable candidates whose allowed
        // accounts include the pinned account (or its cache group).
        let mut pinned: Option<(usize, Pin)> = None;
        let mut dead_pin = false;
        for (index, candidate) in candidates.iter().enumerate() {
            let Some(pin) = Self::live_pin(
                &mut inner,
                &candidate.provider,
                &candidate.model,
                key,
                ttl_ms,
                now_ms,
            ) else {
                continue;
            };
            let allowed_keys = &candidate.account_keys;
            let account_ok = allowed_keys.iter().any(|account_key| {
                account_key == &pin.account_key || config.group_of(account_key) == pin.group
            });
            if !candidate.spendable || !account_ok {
                dead_pin = true;
                continue;
            }
            if pinned
                .as_ref()
                .is_none_or(|(_, known)| pin.last_seen_ms > known.last_seen_ms)
            {
                pinned = Some((index, pin));
            }
        }
        // Cap window is per combo + conversation: two combos sharing a
        // provider/model must not spend each other's cap, and the
        // denominator is every eligible serve of this combo, not
        // only pinned wins (which made the share ~100% by
        // construction). Ordering only reads the window; the serve
        // credits it (record_served_for_combo), so a pinned
        // candidate that fails upstream spends no cap share.
        let window_key = format!("combo\u{1f}{combo_name}\u{1f}{}", key.0);
        let total = inner
            .affinity_window
            .get(&window_key)
            .map(|entry| entry.0)
            .unwrap_or(0);
        let Some((index, pin)) = pinned else {
            if dead_pin {
                inner.stats.combo_affinity_broken += 1;
            }
            inner.dirty = true;
            let pending = self.maybe_save(&mut inner, now_ms, false);
            drop(inner);
            self.finish_save(pending, false);
            return None;
        };
        let win_key = format!(
            "{}\u{1f}{}\u{1f}{}",
            candidates[index].provider, candidates[index].model, pin.account_key
        );
        let wins = inner
            .affinity_window
            .get(&window_key)
            .and_then(|entry| entry.1.get(&win_key).copied())
            .unwrap_or(0);
        let over_cap =
            total >= 10 && (wins as f64) >= affinity_cap_share(spendable) * (total as f64);
        if over_cap {
            inner.stats.combo_affinity_capped += 1;
            inner.dirty = true;
            let pending = self.maybe_save(&mut inner, now_ms, false);
            drop(inner);
            self.finish_save(pending, false);
            return None;
        }
        // No hit/win credit here: ordering is intent, not serve.
        inner.dirty = true;
        let pending = self.maybe_save(&mut inner, now_ms, false);
        drop(inner);
        self.finish_save(pending, false);
        Some(index)
    }

    pub fn snapshot_json(&self, config: &SelectionConfig, now_ms: u64) -> Value {
        let mut inner = self.lock();
        let ttl_ms = config.affinity_ttl_seconds.saturating_mul(1_000);
        // ttl 0 = affinity disabled: no pin is live, and stale pins must
        // not linger in the persisted file or the reported count.
        inner
            .pins
            .retain(|_, pin| ttl_ms > 0 && now_ms.saturating_sub(pin.last_seen_ms) <= ttl_ms);
        let stats = &inner.stats;
        let pinned_selections =
            stats.affinity_hits + stats.affinity_group_hits + stats.affinity_broken;
        let hit_rate = if pinned_selections > 0 {
            (stats.affinity_hits + stats.affinity_group_hits) as f64 / pinned_selections as f64
        } else {
            0.0
        };
        let provider_modes: std::collections::BTreeMap<&str, &str> = config
            .provider_modes
            .iter()
            .map(|(id, mode)| (id.as_str(), mode.as_str()))
            .collect();
        json!({
            "mode": config.mode.as_str(),
            "providerModes": provider_modes,
            "affinityTtlSeconds": config.affinity_ttl_seconds,
            "breakHeadroomThreshold": config.break_headroom_threshold,
            "hysteresis": config.hysteresis,
            "pins": inner.pins.len(),
            "selections": stats.selections,
            "affinityHits": stats.affinity_hits,
            "affinityCapped": stats.affinity_capped,
            "comboSelections": stats.combo_selections,
            "comboAffinityHits": stats.combo_affinity_hits,
            "comboAffinityCapped": stats.combo_affinity_capped,
            "comboAffinityBroken": stats.combo_affinity_broken,
            "comboAffinityScope": "combo+conversation, spendable candidates only, credited on serve",
            // Contract for Eli's quota/selection UI: why balancing
            // looks uneven, in plain words, plus the numbers behind it.
            "affinityShare": if stats.selections > 0 {
                (stats.affinity_hits + stats.affinity_group_hits) as f64
                    / stats.selections as f64
            } else { 0.0 },
            "affinityCap": {
                "formula": "(1 + 1/eligible) / 2",
                "shareFor2": affinity_cap_share(2),
                "shareFor3": affinity_cap_share(3),
            },
            "balancingReason": if stats.affinity_hits + stats.affinity_group_hits > 0 {
                json!("not balancing because affinity (prompt-cache pinning, soft-capped)")
            } else {
                Value::Null
            },
            "affinityGroupHits": stats.affinity_group_hits,
            "affinityBroken": stats.affinity_broken,
            "newConversations": stats.new_conversations,
            "spreads": stats.spreads,
            "affinityHitRate": hit_rate,
            "coldIngestTokens": stats.cold_ingest_tokens,
            "estCacheSavedTokens": stats.est_cache_saved_tokens,
            "cacheSavedSource": "upstream-reported",
            "reasonCounts": stats.reason_counts,
        })
    }
}

/// Highest-random-weight component in [0, 1): stable for a given
/// (conversation, account) pair, independent across accounts.
fn rendezvous(key: &AffinityKey, account_key: &str) -> f64 {
    let digest = hash_hex(&[key.0.as_bytes(), account_key.as_bytes()]);
    let head = u64::from_str_radix(&digest[..16], 16).unwrap_or(0);
    (head >> 11) as f64 / (1u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_affinity_pins_and_caps_herding() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let key = AffinityKey("conv".into());
        let now = 1_000_000u64;
        store.record_served(&config, "pb", "m", &key, "pb", 4096, 0, now);
        let cand = |provider: &str, spendable: bool| ComboAffinityCandidate {
            candidate_id: provider.to_string(),
            provider: provider.to_string(),
            model: "m".to_string(),
            spendable,
            account_keys: vec![provider.to_string()],
        };
        let candidates = vec![cand("pa", true), cand("pb", true)];
        assert_eq!(
            store.combo_pin_index(&config, "combo-a", &key, 4096, &candidates, now),
            Some(1)
        );
        // Dead pin: pinned candidate not spendable -> no hit, broken counted.
        let dead = vec![cand("pa", true), cand("pb", false), cand("pc", true)];
        assert_eq!(
            store.combo_pin_index(&config, "combo-a", &key, 4096, &dead, now),
            None
        );
        // A different combo has its own cap window.
        assert_eq!(
            store.combo_pin_index(&config, "combo-b", &key, 4096, &candidates, now),
            Some(1)
        );
        // Ordering alone credits nothing: repeated ordering neither
        // counts hits nor spends cap share, so it never caps.
        for _ in 0..40 {
            assert_eq!(
                store.combo_pin_index(&config, "combo-a", &key, 4096, &candidates, now),
                Some(1)
            );
        }
        let snap = store.snapshot_json(&config, now);
        assert_eq!(snap["comboAffinityHits"].as_u64().unwrap(), 0);
        assert_eq!(snap["comboAffinityCapped"].as_u64().unwrap(), 0);
        // Serves credit the window; the cap then sheds herding.
        let mut capped = false;
        for _ in 0..40 {
            match store.combo_pin_index(&config, "combo-a", &key, 4096, &candidates, now) {
                Some(_) => store.record_served_for_combo(
                    &config,
                    Some("combo-a"),
                    true,
                    true,
                    "pb",
                    "m",
                    &key,
                    "pb",
                    4096,
                    0,
                    now,
                ),
                None => {
                    capped = true;
                    break;
                }
            }
        }
        assert!(capped, "soft cap must shed herding on served share");
        let snap = store.snapshot_json(&config, now);
        assert!(snap["comboAffinityHits"].as_u64().unwrap() > 0);
        assert!(snap["comboAffinityCapped"].as_u64().unwrap() > 0);
        assert_eq!(snap["comboAffinityBroken"].as_u64().unwrap(), 1);
    }

    #[test]
    fn selection_alone_never_credits_the_affinity_cap() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let pool = accounts(3, 0.9);
        let k = key("ordering-only");
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 1_000);
        // Repeated selection without a serve: the pin keeps winning
        // and the cap never fires on intent alone.
        for i in 0..40 {
            let (index, reason) =
                store.select(&config, "p", "m", &k, 50_000, &pool, i, 2_000 + i as u64);
            assert_eq!(index, 0);
            assert_eq!(reason, SelectionReason::AffinityHit);
        }
    }

    fn accounts(n: usize, headroom: f64) -> Vec<AccountSignals> {
        (0..n)
            .map(|i| AccountSignals {
                account_key: format!("conn-{i}"),
                headroom,
                inflight: 0,
                last_used_ms: 0,
                cost: 1,
                index: i,
                priority: None,
            })
            .collect()
    }

    fn key(id: &str) -> AffinityKey {
        AffinityKey(hash_hex(&[id.as_bytes()]))
    }

    #[test]
    fn affinity_key_is_stable_across_turns_and_hides_text() {
        let turn1 = json!({"model":"m","system":"secret system","tools":[{"name":"t"}],
            "messages":[{"role":"user","content":"hello secret"}]});
        let turn2 = json!({"model":"m","system":"secret system","tools":[{"name":"t"}],
            "messages":[{"role":"user","content":"hello secret"},
                        {"role":"assistant","content":"hi"},
                        {"role":"user","content":"next question"}]});
        let (k1, _) = affinity_for_request(None, &turn1, 10_000);
        let (k2, prefix2) = affinity_for_request(None, &turn2, 10_000);
        assert_eq!(k1, k2);
        assert!(!k1.0.contains("secret"));
        assert!(prefix2 < 10_000);
        let (k3, _) = affinity_for_request(Some("sess-1"), &turn1, 10_000);
        let (k4, _) = affinity_for_request(Some("sess-1"), &turn2, 10_000);
        assert_eq!(k3, k4);
        assert_ne!(k1, k3);
    }

    #[test]
    fn explicit_session_survives_dynamic_system_prompt() {
        let turn1 =
            json!({"system":"date: 2026-12-18","messages":[{"role":"user","content":"hi"}]});
        let turn2 = json!({"system":"date: 2026-12-19","tools":[{"name":"new"}],
            "messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},
                        {"role":"user","content":"next"}]});
        let (k1, _) = affinity_for_request(Some("sess-9"), &turn1, 10_000);
        let (k2, _) = affinity_for_request(Some("sess-9"), &turn2, 10_000);
        assert_eq!(k1, k2, "session identity must not depend on prefix bytes");
        let (k3, _) = affinity_for_request(Some("sess-10"), &turn1, 10_000);
        assert_ne!(k1, k3);
    }

    #[test]
    fn critical_pin_still_prefers_warm_group_sibling() {
        let store = SelectionStore::default();
        let mut config = SelectionConfig::default();
        config.cache_groups.insert("conn-0".into(), "org-a".into());
        config.cache_groups.insert("conn-1".into(), "org-a".into());
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 100_000, 0, 1_000);
        let mut pool = accounts(3, 0.9);
        pool[0].headroom = 0.01; // pinned account quota-critical
        let (index, reason) = store.select(&config, "p", "m", &k, 100_000, &pool, 0, 2_000);
        assert_eq!(pool[index].account_key, "conn-1");
        assert_eq!(reason, SelectionReason::AffinityGroup);
    }

    #[test]
    fn expired_pin_served_again_counts_cold_not_warm() {
        let store = SelectionStore::default();
        let config = SelectionConfig {
            affinity_ttl_seconds: 60,
            ..SelectionConfig::default()
        };
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 1_000);
        // Same account, but past TTL: cold ingest, no cache-saved credit.
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 200_000);
        let snap = store.snapshot_json(&config, 200_000);
        assert_eq!(snap["estCacheSavedTokens"], 0);
        assert_eq!(snap["pins"], 1);
    }

    #[test]
    fn affinity_soft_cap_stops_one_account_taking_everything() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let pool = accounts(3, 0.9);
        let k = key("same-system-prompt");
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 1_000);
        let mut picks = std::collections::HashMap::new();
        let mut capped = 0;
        for i in 0..60 {
            let (index, reason) =
                store.select(&config, "p", "m", &k, 50_000, &pool, i, 2_000 + i as u64);
            if reason == SelectionReason::AffinityCapped {
                capped += 1;
            }
            *picks.entry(index).or_insert(0usize) += 1;
            store.record_served(
                &config,
                "p",
                "m",
                &k,
                &pool[index].account_key,
                50_000,
                0,
                2_000 + i as u64,
            );
        }
        let top = picks.values().copied().max().unwrap_or(0);
        assert!(top < 60, "one account took everything: {picks:?}");
        assert!(top <= 45, "soft cap (2/3) not honoured: {picks:?}");
        assert!(capped > 0, "cap never reported: {picks:?}");
        // Cap counts from ~10 and rotates cold picks: every account
        // serves, the herd does not just move to one sibling
        // (Roxy r28: 29/31/0 over 60).
        assert_eq!(picks.len(), 3, "all accounts must serve: {picks:?}");
        let snap = store.snapshot_json(&config, 3_000);
        assert!(
            snap["balancingReason"]
                .as_str()
                .unwrap()
                .contains("affinity"),
            "{snap}"
        );
        assert!(snap["affinityCapped"].as_u64().unwrap() > 0, "{snap}");
    }

    #[test]
    fn cache_savings_only_from_reported_cache_reads() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 1_000);
        // Warm serves with no upstream cache report: no savings.
        for i in 0..5 {
            store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 2_000 + i);
        }
        let snap = store.snapshot_json(&config, 3_000);
        assert_eq!(snap["estCacheSavedTokens"], 0, "{snap}");
        assert_eq!(snap["cacheSavedSource"], "upstream-reported");
        // Reported cache reads count at the discount, capped at prefix.
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 10_000, 4_000);
        let snap = store.snapshot_json(&config, 5_000);
        assert_eq!(snap["estCacheSavedTokens"], 9_000, "{snap}");
    }

    #[test]
    fn tiny_identical_prompts_do_not_pin_or_fabricate_savings() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let k = key("tiny");
        for i in 0..30 {
            store.record_served(&config, "p", "m", &k, "conn-0", 29, 0, 1_000 + i);
        }
        let snap = store.snapshot_json(&config, 2_000);
        assert_eq!(snap["pins"], 0, "{snap}");
        assert_eq!(snap["estCacheSavedTokens"], 0, "{snap}");
    }

    #[test]
    fn same_conversation_stays_pinned_and_new_ones_spread() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let pool = accounts(5, 0.9);
        let mut first_picks = std::collections::HashSet::new();
        for conv in 0..40 {
            let k = key(&format!("conv-{conv}"));
            let (index, reason) = store.select(&config, "p", "m", &k, 50_000, &pool, conv, 1_000);
            assert_eq!(reason, SelectionReason::NewConversation);
            first_picks.insert(index);
            store.record_served(
                &config,
                "p",
                "m",
                &k,
                &pool[index].account_key,
                50_000,
                0,
                1_000,
            );
            for turn in 0..5 {
                let (again, reason) =
                    store.select(&config, "p", "m", &k, 50_000, &pool, conv + turn, 2_000);
                assert_eq!(again, index, "turn {turn} moved accounts");
                assert_eq!(reason, SelectionReason::AffinityHit);
            }
        }
        assert!(first_picks.len() >= 3, "spread too narrow: {first_picks:?}");
    }

    #[test]
    fn huge_prefix_pins_harder_than_tiny() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 100_000, 0, 1_000);
        let mut pool = accounts(2, 0.9);
        pool[0].headroom = 0.25; // pinned account much busier
        pool[1].headroom = 0.95;
        let (index, reason) = store.select(&config, "p", "m", &k, 100_000, &pool, 0, 2_000);
        assert_eq!((index, reason), (0, SelectionReason::AffinityHit));
        // Same headroom gap, tiny prefix: affinity is worth nothing, move.
        // Reason is Spread, not AffinityBroken: below the cache-worth
        // floor affinity is deliberately not applied at all (tiny
        // prompts must not pin), so nothing was "broken".
        let (index, reason) = store.select(&config, "p", "m", &k, 200, &pool, 0, 2_000);
        assert_eq!((index, reason), (1, SelectionReason::Spread));
    }

    #[test]
    fn critical_headroom_breaks_pin_before_429() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 100_000, 0, 1_000);
        let mut pool = accounts(2, 0.9);
        pool[0].headroom = 0.01; // below break threshold
        let (index, reason) = store.select(&config, "p", "m", &k, 100_000, &pool, 0, 2_000);
        assert_eq!((index, reason), (1, SelectionReason::AffinityBroken));
        // Failover re-pins; next turn sticks to the sibling.
        store.record_served(&config, "p", "m", &k, "conn-1", 100_000, 0, 3_000);
        pool[0].headroom = 0.9;
        let (index, reason) = store.select(&config, "p", "m", &k, 100_000, &pool, 0, 4_000);
        assert_eq!((index, reason), (1, SelectionReason::AffinityHit));
    }

    #[test]
    fn same_group_account_counts_as_warm() {
        let store = SelectionStore::default();
        let mut config = SelectionConfig::default();
        config.cache_groups.insert("conn-0".into(), "org-a".into());
        config.cache_groups.insert("conn-1".into(), "org-a".into());
        let k = key("conv");
        store.record_served(&config, "p", "m", &k, "conn-0", 50_000, 0, 1_000);
        // conn-0 hard-filtered out of the pool; conn-1 shares the org cache.
        let pool = vec![accounts(3, 0.9)[1].clone(), accounts(3, 0.9)[2].clone()];
        let (index, reason) = store.select(&config, "p", "m", &k, 50_000, &pool, 0, 2_000);
        assert_eq!(pool[index].account_key, "conn-1");
        assert_eq!(reason, SelectionReason::AffinityGroup);
    }

    #[test]
    fn ttl_expiry_and_persistence_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let config = SelectionConfig {
            affinity_ttl_seconds: 60,
            ..SelectionConfig::default()
        };
        let k = key("conv");
        {
            let store = SelectionStore::new(Some(&dir));
            store.record_served(&config, "p", "m", &k, "conn-2", 50_000, 0, 10_000);
            store.flush(10_000);
        }
        let text = std::fs::read_to_string(dir.join(FILE_NAME)).unwrap();
        assert!(!text.contains("secret"), "no prompt text persisted: {text}");
        let store = SelectionStore::new(Some(&dir));
        let pool = accounts(4, 0.9);
        let (index, reason) = store.select(&config, "p", "m", &k, 50_000, &pool, 0, 20_000);
        assert_eq!((index, reason), (2, SelectionReason::AffinityHit));
        // Past TTL: pin gone, treated as new.
        let (_, reason) = store.select(&config, "p", "m", &k, 50_000, &pool, 0, 200_000);
        assert_eq!(reason, SelectionReason::NewConversation);
    }

    #[test]
    fn force_flush_waits_out_a_held_restore_gate() {
        // Regression: flush promised force-persist but finish_save
        // used the non-blocking restore gate, so a gate held by
        // another thread (a restore, or a parallel test) made the
        // flush silently no-op and the file never landed.
        let _serial = crate::server::backup::restore_gate_test_serial();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let config = SelectionConfig::default();
        let k = key("conv");
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _gate = crate::server::backup::restore_writer_gate();
            held_tx.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
        });
        held_rx.recv().unwrap();
        let store = SelectionStore::new(Some(&dir));
        store.record_served(&config, "p", "m", &k, "conn-2", 50_000, 0, 10_000);
        store.flush(10_000);
        holder.join().unwrap();
        let text = std::fs::read_to_string(dir.join(FILE_NAME))
            .expect("force flush must land the file once the gate frees");
        assert!(text.contains("conn-2"), "pin persisted: {text}");
    }

    #[test]
    fn pin_bound_holds_under_distinct_sessions_and_on_load() {
        // Soak regression: affinity state must stay bounded no matter
        // how many distinct sessions arrive, eviction must be batched
        // (not an oldest-scan per insert at the cap), and an oversized
        // persisted file must be trimmed on load, newest kept.
        let config = SelectionConfig::default();
        let store = SelectionStore::default();
        for i in 0..(MAX_PINS + 10) {
            store.record_served(
                &config,
                "p",
                "m",
                &key(&format!("conv-{i}")),
                "conn-0",
                50_000,
                0,
                1_000 + i as u64,
            );
        }
        let pins = store.lock().pins.len();
        assert!(pins <= MAX_PINS, "pins bounded: {pins}");
        assert!(
            pins <= MAX_PINS - EVICT_BATCH + 10,
            "batch eviction freed a batch, not one slot: {pins}"
        );
        // Newest conversation still pinned; the oldest was evicted.
        let pool = accounts(2, 0.9);
        let (_, reason) = store.select(
            &config,
            "p",
            "m",
            &key(&format!("conv-{}", MAX_PINS + 9)),
            50_000,
            &pool,
            0,
            1_000 + (MAX_PINS + 10) as u64,
        );
        assert_eq!(reason, SelectionReason::AffinityHit);

        // Oversized file on disk: trimmed to the bound on load.
        let tmp = tempfile::tempdir().unwrap();
        let mut persisted = Persisted::default();
        for i in 0..(MAX_PINS + 500) {
            persisted.pins.insert(
                format!("p\u{1f}m\u{1f}k{i}"),
                Pin {
                    provider: "p".into(),
                    model: "m".into(),
                    account_key: "conn-0".into(),
                    group: "conn-0".into(),
                    est_prefix_tokens: 1,
                    created_ms: i as u64,
                    last_seen_ms: i as u64,
                    hits: 0,
                },
            );
        }
        std::fs::write(
            tmp.path().join(FILE_NAME),
            serde_json::to_string(&persisted).unwrap(),
        )
        .unwrap();
        let loaded = SelectionStore::new(Some(tmp.path()));
        let inner = loaded.lock();
        assert_eq!(inner.pins.len(), MAX_PINS);
        assert!(
            inner.pins.values().all(|pin| pin.last_seen_ms >= 500),
            "oldest pins trimmed on load, newest kept"
        );
    }

    #[test]
    fn explicit_priority_breaks_near_ties_but_never_overrides_quota() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        // Equal accounts, tiny request (no affinity/rendezvous): the
        // operator's #1 wins even from the back of the pool order.
        let mut pool = accounts(2, 0.9);
        pool[0].priority = Some(2);
        pool[1].priority = Some(1);
        let (index, _) = store.select(&config, "p", "m", &key("c"), 200, &pool, 0, 1_000);
        assert_eq!(index, 1, "priority #1 must win a near-tie");
        // No explicit priority anywhere: pool order still decides.
        let pool = accounts(2, 0.9);
        let (index, _) = store.select(&config, "p", "m", &key("c"), 200, &pool, 0, 1_000);
        assert_eq!(index, 0);
        // A #1 account nearly out of quota loses to a healthy #2:
        // priority is a preference, not strict failover.
        let mut pool = accounts(2, 0.9);
        pool[0].priority = Some(1);
        pool[0].headroom = 0.05;
        pool[1].priority = Some(2);
        let (index, _) = store.select(&config, "p", "m", &key("c"), 200, &pool, 0, 1_000);
        assert_eq!(index, 1, "quota headroom must beat priority");
        assert!(priority_bonus(Some(1)) > priority_bonus(Some(2)));
        assert_eq!(priority_bonus(None), 0.0);
        assert_eq!(priority_bonus(Some(0)), 0.0);
    }

    #[test]
    fn legacy_modes_still_work() {
        let store = SelectionStore::default();
        let pool = accounts(3, 0.5);
        let rr = SelectionConfig {
            mode: SelectionMode::RoundRobin,
            ..SelectionConfig::default()
        };
        let picks: Vec<usize> = (0..3)
            .map(|offset| {
                store
                    .select(&rr, "p", "m", &key("c"), 50_000, &pool, offset, 1_000)
                    .0
            })
            .collect();
        assert_eq!(picks, vec![0, 1, 2]);
        let mut pool = accounts(3, 0.5);
        pool[2].headroom = 0.99;
        let headroom = SelectionConfig {
            mode: SelectionMode::Headroom,
            ..SelectionConfig::default()
        };
        let (index, reason) = store.select(&headroom, "p", "m", &key("c"), 50_000, &pool, 0, 1_000);
        assert_eq!((index, reason), (2, SelectionReason::Headroom));
    }

    #[test]
    fn per_provider_mode_override_is_honored_and_scoped() {
        let store = SelectionStore::default();
        // Global smart, provider "rr-provider" overridden to round-robin:
        // picks rotate by offset instead of following affinity/headroom.
        let mut config = SelectionConfig::default();
        config
            .provider_modes
            .insert("rr-provider".into(), SelectionMode::RoundRobin);
        let pool = accounts(3, 0.5);
        let picks: Vec<(usize, SelectionReason)> = (0..3)
            .map(|offset| {
                store.select(
                    &config,
                    "rr-provider",
                    "m",
                    &key("c"),
                    50_000,
                    &pool,
                    offset,
                    1_000,
                )
            })
            .collect();
        assert_eq!(
            picks,
            vec![
                (0, SelectionReason::RoundRobin),
                (1, SelectionReason::RoundRobin),
                (2, SelectionReason::RoundRobin),
            ]
        );
        // A different provider still uses the gateway-wide smart mode.
        let (_, reason) = store.select(&config, "other", "m", &key("c"), 50_000, &pool, 1, 1_000);
        assert_ne!(reason, SelectionReason::RoundRobin);
        assert_eq!(config.mode_for("rr-provider"), SelectionMode::RoundRobin);
        assert_eq!(config.mode_for("other"), SelectionMode::Smart);
        assert_eq!(config.provider_mode("other"), None);

        // Reverse: global round-robin, one provider overridden to
        // headroom — the most-headroom account wins for that provider
        // regardless of rotation offset.
        let mut config = SelectionConfig {
            mode: SelectionMode::RoundRobin,
            ..SelectionConfig::default()
        };
        config
            .provider_modes
            .insert("quota-provider".into(), SelectionMode::Headroom);
        let mut pool = accounts(3, 0.5);
        pool[2].headroom = 0.99;
        let (index, reason) = store.select(
            &config,
            "quota-provider",
            "m",
            &key("c"),
            50_000,
            &pool,
            0,
            1_000,
        );
        assert_eq!((index, reason), (2, SelectionReason::Headroom));
        let (index, reason) =
            store.select(&config, "other", "m", &key("c"), 50_000, &pool, 0, 1_000);
        assert_eq!((index, reason), (0, SelectionReason::RoundRobin));
    }

    #[test]
    fn provider_modes_serde_and_validation() {
        // Documents written before provider_modes existed still load.
        let legacy: SelectionConfig = serde_json::from_str(r#"{"mode":"headroom"}"#).unwrap();
        assert!(legacy.provider_modes.is_empty());
        assert_eq!(legacy.mode_for("anthropic"), SelectionMode::Headroom);

        let mut config = SelectionConfig::default();
        config
            .provider_modes
            .insert("openai-compatible-relay".into(), SelectionMode::RoundRobin);
        let text = serde_json::to_string(&config).unwrap();
        assert!(
            text.contains(r#""provider_modes":{"openai-compatible-relay":"round-robin"}"#),
            "{text}"
        );
        let back: SelectionConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back, config);
        assert!(config.validate().is_empty());

        config
            .provider_modes
            .insert("bad/id".into(), SelectionMode::Smart);
        assert!(
            config
                .validate()
                .iter()
                .any(|e| e.contains("provider_modes")),
            "{:?}",
            config.validate()
        );
        assert!(valid_provider_id("anthropic"));
        assert!(!valid_provider_id(""));
        assert!(!valid_provider_id("a b"));
        assert!(!valid_provider_id("a|b"));
    }

    /// Multi-turn simulation: 24 conversations x 25 turns, 6 accounts,
    /// per-account budget of 90 requests in the run window, cache warm only
    /// on the account that served the previous turn (within TTL). Round
    /// robin rotates every turn; smart pins conversations and spreads new
    /// ones. Counts cache hits and quota refusals (429s).
    #[test]
    fn simulation_smart_beats_round_robin_on_cache_and_quota() {
        #[derive(Clone, Copy, PartialEq)]
        enum Mode {
            RoundRobin,
            Smart,
        }
        fn run(mode: Mode) -> (u64, u64, u64) {
            let store = SelectionStore::default();
            let config = SelectionConfig {
                mode: match mode {
                    Mode::RoundRobin => SelectionMode::RoundRobin,
                    Mode::Smart => SelectionMode::Smart,
                },
                ..SelectionConfig::default()
            };
            let n_accounts = 6usize;
            let budget = 90u64;
            let mut used = vec![0u64; n_accounts];
            let mut warm_on: HashMap<usize, usize> = HashMap::new();
            let (mut hits, mut refusals, mut served) = (0u64, 0u64, 0u64);
            let mut cursor = 0usize;
            for turn in 0..25u64 {
                for conv in 0..25usize {
                    let now = 1_000 + turn * 60_000;
                    // Eligible = budget left; headroom = remaining fraction.
                    let pool: Vec<AccountSignals> = (0..n_accounts)
                        .filter(|&i| used[i] < budget)
                        .map(|i| AccountSignals {
                            account_key: format!("conn-{i}"),
                            headroom: 1.0 - used[i] as f64 / budget as f64,
                            inflight: 0,
                            last_used_ms: 0,
                            cost: 1,
                            index: i,
                            priority: None,
                        })
                        .collect();
                    if pool.is_empty() {
                        refusals += 1;
                        continue;
                    }
                    let k = key(&format!("conv-{conv}"));
                    let (pick, _) = store.select(&config, "p", "m", &k, 60_000, &pool, cursor, now);
                    cursor += 1;
                    let account = pool[pick].index;
                    if warm_on.get(&conv) == Some(&account) {
                        hits += 1;
                    }
                    used[account] += 1;
                    served += 1;
                    warm_on.insert(conv, account);
                    store.record_served(
                        &config,
                        "p",
                        "m",
                        &k,
                        &format!("conn-{account}"),
                        60_000,
                        0,
                        now,
                    );
                }
            }
            (hits, refusals, served)
        }
        let (rr_hits, rr_refusals, rr_served) = run(Mode::RoundRobin);
        let (smart_hits, smart_refusals, smart_served) = run(Mode::Smart);
        eprintln!(
            "simulation: rr hits={rr_hits} refusals={rr_refusals} served={rr_served};              smart hits={smart_hits} refusals={smart_refusals} served={smart_served}"
        );
        // 625 requests, 540 budget: both refuse the overflow; smart must
        // not refuse more, and must keep conversations cache-warm.
        assert_eq!(rr_served, smart_served);
        assert!(smart_refusals <= rr_refusals);
        assert!(
            smart_hits > rr_hits * 4,
            "smart hits {smart_hits} vs rr {rr_hits}"
        );
        assert!(
            smart_hits > 400,
            "smart should keep most turns warm: {smart_hits}/600 repeat turns"
        );
    }

    #[test]
    fn first_failure_does_not_exile_account_forever() {
        let store = SelectionStore::default();
        let config = SelectionConfig::default();
        // One failure as the first sample, sibling proven healthy.
        store.record_outcome_at("conn-0", 4_000, false, 1_000);
        for _ in 0..20 {
            store.record_outcome_at("conn-1", 300, true, 1_000);
        }
        let pool = accounts(2, 0.9);
        // Immediately after, the healthy sibling wins...
        let (index, _) = store.select(&config, "p", "m", &key("c1"), 0, &pool, 0, 2_000);
        assert_eq!(pool[index].account_key, "conn-1");
        // ...but after decay the failed account is competitive again
        // (exploration + half-life), not exiled until restart.
        let later = 1_000 + 3_600_000;
        let mut picks = std::collections::HashSet::new();
        for conv in 0..20 {
            let (index, _) = store.select(
                &config,
                "p",
                "m",
                &key(&format!("later-{conv}")),
                0,
                &pool,
                0,
                later,
            );
            picks.insert(pool[index].account_key.clone());
        }
        assert!(
            picks.contains("conn-0"),
            "decayed account never retried: {picks:?}"
        );
    }

    #[test]
    fn one_slow_first_sample_does_not_exile_in_distribution() {
        // Live regression: one pinned 3s success, then 30 direct draws
        // went 30/30 to the sibling. Exploration must give the sampled
        // account a real share immediately, not only after decay.
        for slow in [true, false] {
            let store = SelectionStore::default();
            let config = SelectionConfig::default();
            store.record_outcome_at("conn-0", if slow { 3_000 } else { 500 }, slow, 1_000);
            let pool = accounts(2, 0.9);
            let mut sibling = 0;
            for draw in 0..30 {
                let (index, _) = store.select(
                    &config,
                    "p",
                    "m",
                    &key(&format!("d{draw}")),
                    0,
                    &pool,
                    draw,
                    2_000,
                );
                if pool[index].account_key == "conn-1" {
                    sibling += 1;
                }
            }
            assert!(sibling < 27, "slow={slow}: sibling took {sibling}/30 draws");
            assert!(
                sibling > 15,
                "slow={slow}: greedy winner lost its majority ({sibling}/30)"
            );
        }
    }
    #[test]
    fn reload_invalidates_an_in_flight_pre_restore_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = SelectionStore::new(Some(dir.path()));
        let pending = {
            let mut inner = store.lock();
            inner.dirty = true;
            store.maybe_save(&mut inner, 1_000, true)
        };
        assert!(pending.is_some());
        // Restore writes its own document, then reloads.
        let restored = serde_json::to_string(&Persisted::default()).unwrap();
        std::fs::write(dir.path().join(FILE_NAME), &restored).unwrap();
        store.reload(dir.path());
        store.finish_save(pending, false);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE_NAME)).unwrap(),
            restored,
            "stale snapshot must not land over the restored file"
        );
    }
}
