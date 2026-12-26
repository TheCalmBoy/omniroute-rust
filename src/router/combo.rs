//! Combo routing strategies (parity: `src/shared/constants/routingStrategies.ts`
//! + `open-sse/services/combo.ts`).
//!
//! A "combo" is an ordered list of provider targets tried until one succeeds.
//! The strategy decides the candidate ordering; MAX_COMBO_DEPTH bounds how
//! deep a chain may recurse; MAX_GLOBAL_ATTEMPTS bounds total upstream tries.

use crate::server::combos_admin::{ComboRuntimeConfig, ComboTarget, ManagedCombo};
use crate::state::AppState;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// Hard limits (comboPredicates.ts).
pub const MAX_COMBO_DEPTH: usize = 8;
pub const MAX_COMBO_DEPTH_HARD: usize = 10;
pub const MAX_GLOBAL_ATTEMPTS: usize = 30;
/// Hard cap on candidates one combo expansion may materialise. Depth alone
/// does not bound branching: 10 steps x 10 steps x 10 leaves is 1,000
/// candidates built per request. Expansion stops at the cap instead.
pub const MAX_EXPANDED_CANDIDATES: usize = 256;
/// Hard cap on spec visits one top-level combo expansion may make, in
/// either expander (dispatch or configured-members). The candidate/member
/// caps bound what expansion *materialises*; they do not bound what it
/// *examines*: a diamond of nested combos whose leaves are all pruned
/// (schedule, local lane, cycle, depth, empty inner) yields no candidate
/// to charge, so traversal grew with the planted graph. Every spec
/// iteration is charged against this budget before any skip path, so one
/// expansion's *spec traversal* is bounded by a constant independent of
/// the graph. Costs outside that bound are once per top-level expansion
/// rather than per node: the lazy combo-definition snapshot clones the
/// managed store (plus config combos) on first nested lookup, and the
/// local-lane opt-in set snapshots `providers_with_keys` on first
/// local-lane spec, so both are proportional to store size. One
/// request resolution shares a single context across every root it
/// tries (named mirrors, then combos declaring a bare model), so
/// planted diamond roots cannot multiply the budget — or the store
/// snapshot — by root count; a caller listing many combos (models
/// listing) still pays per combo it lists. Sized
/// well above any legal single combo (1024 providers + 1024 targets)
/// and the configured-member cap, so only pathological graphs reach it;
/// exhaustion truncates honestly (dispatch: `expansion_truncated`;
/// configured: `unprovable`, which denies).
pub const MAX_EXPANSION_VISITS: usize = 16_384;
/// Disabled/empty step-metadata entries scanned per visit charged.
/// Scanning one is a flag/emptiness check, far cheaper than a spec
/// visit, so charging them 1:1 false-truncated legal disabled-heavy
/// aggregators (16 nested combos x 1024 mostly-disabled targets); not
/// charging them at all left the scan an uncharged amplifier. At this
/// rate total scan work stays within a constant factor of the visit
/// budget while a legal disabled-heavy graph fits comfortably.
const DISABLED_SCAN_PER_VISIT: usize = 16;
pub const MAX_GLOBAL_ATTEMPTS_HARD: usize = 200;
pub const MAX_FALLBACK_WAIT_MS: u64 = 5_000;
pub const COMBO_LOOP_SAFETY_TIMEOUT_MS: u64 = 10 * 60 * 1_000;
pub const COMBO_SAFETY_DRAIN_MS: u64 = 2_000;
pub const UNAVAILABLE_LABEL_GRACE_MS: u64 = 60_000;

/// The per-request global attempt budget: every actual upstream dispatch —
/// a candidate's first try, a sibling-account retry, a free-lane credential
/// rotation or warm-session retry, and a subscription refresh retry — takes
/// one slot before it goes on the wire, so [`MAX_GLOBAL_ATTEMPTS`] bounds
/// the real number of upstream calls one client request can fan out to and
/// the terminal `attempts:` count is that same number. Candidates skipped
/// by a local gate never take a slot: they never dispatched. Clones share
/// one counter; the dispatch loops are sequential, the atomic only exists
/// so the budget can ride in contexts that cross `await` points.
#[derive(Debug, Clone)]
pub struct AttemptBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl AttemptBudget {
    pub fn new() -> Self {
        Self::with_limit(MAX_GLOBAL_ATTEMPTS)
    }

    pub fn with_limit(limit: usize) -> Self {
        Self {
            used: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    /// Take one dispatch slot. `false` means the cap is spent and the
    /// caller must not dispatch.
    pub fn try_take(&self) -> bool {
        self.used
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |used| {
                (used < self.limit).then_some(used + 1)
            })
            .is_ok()
    }

    /// Dispatches taken so far — the accurate terminal attempt count.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }

    pub fn exhausted(&self) -> bool {
        self.used() >= self.limit
    }
}

/// Canonical strategy ids (for /v1 + validation). Collapsed to honest
/// names (Pedro, 2026-12-22): the smart family is just `smart`, and
/// declared-order routing is just `priority`. Legacy spellings live in
/// [`LEGACY_STRATEGY_ALIASES`] and migrate on read/import; they are
/// rejected on write with the canonical name in the error, and a saved
/// combo's stored spelling is never silently rewritten.
pub const STRATEGIES: [&str; 10] = [
    "priority",
    "round-robin",
    "weighted",
    "random",
    "least-used",
    "p2c",
    "cost-optimized",
    "context-optimized",
    "lkgp",
    "smart",
];

/// Legacy alias -> canonical strategy. These names promised distinct
/// quota/reset/cache/decision/fill-first/auto semantics the gateway
/// never had (all were `smart` or declared order), so they collapse
/// onto what they actually did. Stored combos keep routing through
/// this migration; new writes must use the canonical name.
pub const LEGACY_STRATEGY_ALIASES: [(&str, &str); 18] = [
    ("failover", "priority"),
    ("fill-first", "priority"),
    ("auto", "priority"),
    ("roundrobin", "round-robin"),
    ("rr", "round-robin"),
    ("usage", "least-used"),
    ("cost", "cost-optimized"),
    ("context", "context-optimized"),
    ("last-known-good", "lkgp"),
    ("cache-optimized", "smart"),
    ("quota-weighted", "smart"),
    ("quota-share", "smart"),
    ("reset-aware", "smart"),
    ("reset-window", "smart"),
    ("weekly-reset", "smart"),
    ("reset-window-order", "smart"),
    ("decision", "smart"),
    ("strict-random", "random"),
];

/// Back-compat name for the alias table.
pub const STRATEGY_ALIASES: [(&str, &str); 18] = LEGACY_STRATEGY_ALIASES;

/// Built-in auto-router model ids: exactly two honest routers.
/// `auto/best` = widest-context model per keyed provider;
/// `auto/free` = zero-cost roster only.
pub const AUTO_COMBO_NAMES: [&str; 2] = ["auto/best", "auto/free"];

/// Legacy auto ids -> canonical. The suffixes (fast/vision/coding/
/// opus/...) never changed the resolver, so they collapse onto
/// `auto/best`; the free spellings onto `auto/free`. Requests and
/// combo steps naming a legacy id migrate at resolve time; listings
/// and presets only advertise the canonical two.
pub const LEGACY_AUTO_COMBO_NAMES: [(&str, &str); 17] = [
    ("auto/best-coding", "auto/best"),
    ("auto/best-reasoning", "auto/best"),
    ("auto/best-fast", "auto/best"),
    ("auto/best-vision", "auto/best"),
    ("auto/best-chat", "auto/best"),
    ("auto/best-coding-fast", "auto/best"),
    ("auto/pro-coding", "auto/best"),
    ("auto/pro-reasoning", "auto/best"),
    ("auto/pro-vision", "auto/best"),
    ("auto/pro-chat", "auto/best"),
    ("auto/pro-fast", "auto/best"),
    ("auto/coding", "auto/best"),
    ("auto/fast", "auto/best"),
    ("auto/chat", "auto/best"),
    ("auto/claude-opus", "auto/best"),
    ("auto/claude-sonnet", "auto/best"),
    ("auto/best-free", "auto/free"),
];

/// Canonical auto id for a canonical or legacy spelling.
pub fn canonical_auto_name(name: &str) -> Option<&'static str> {
    if let Some(canonical) = AUTO_COMBO_NAMES.iter().find(|id| **id == name) {
        return Some(canonical);
    }
    LEGACY_AUTO_COMBO_NAMES
        .iter()
        .find(|(legacy, _)| *legacy == name)
        .map(|(_, canonical)| *canonical)
}

/// Auto ids that mean "zero-cost models only" (canonical + legacy).
pub const AUTO_FREE_COMBO_NAMES: [&str; 2] = ["auto/best-free", "auto/free"];

/// Upper bound on the free chain: enough for the discovered Zen roster plus a
/// few free ids on other providers, without letting one request fan out across
/// every provider (the dispatch loop caps total attempts at
/// [`MAX_GLOBAL_ATTEMPTS`] anyway).
pub const AUTO_FREE_MAX_CANDIDATES: usize = 12;

/// Canonical strategy for a known id or legacy alias, `None` for
/// anything else. Write paths reject legacy spellings (see
/// [`legacy_strategy_migration`]) and unknown names with a 400 so a
/// typo cannot silently become `priority`; stored config still boots
/// via [`normalize_strategy`]'s fallback.
pub fn try_normalize_strategy(s: &str) -> Option<&'static str> {
    let key = s.trim().to_ascii_lowercase();
    if let Some(canonical) = STRATEGIES.iter().find(|id| **id == key) {
        return Some(canonical);
    }
    LEGACY_STRATEGY_ALIASES
        .iter()
        .find(|(alias, _)| *alias == key)
        .map(|(_, canonical)| *canonical)
}

/// Is this a canonical strategy id, as new writes must spell it?
pub fn is_canonical_strategy(s: &str) -> bool {
    let key = s.trim().to_ascii_lowercase();
    STRATEGIES.contains(&key.as_str())
}

/// If `s` is a legacy spelling, the canonical name it collapsed to.
pub fn legacy_strategy_migration(s: &str) -> Option<&'static str> {
    let key = s.trim().to_ascii_lowercase();
    if STRATEGIES.contains(&key.as_str()) {
        return None;
    }
    LEGACY_STRATEGY_ALIASES
        .iter()
        .find(|(alias, _)| *alias == key)
        .map(|(_, canonical)| *canonical)
}

/// Write-path validation message for a strategy, `None` when the
/// spelling is canonical. Legacy names get an explicit migration
/// error naming the honest replacement; unknown names are rejected
/// outright — never silently ordered as `priority`.
pub fn strategy_write_error(s: &str) -> Option<String> {
    if is_canonical_strategy(s) {
        return None;
    }
    match legacy_strategy_migration(s) {
        Some(canonical) => Some(format!(
            "strategy \"{}\" was collapsed to \"{canonical}\"; save it as \"{canonical}\"",
            s.trim()
        )),
        None => Some(format!(
            "unknown strategy \"{}\" (expected one of {})",
            s.trim(),
            accepted_strategy_names()
        )),
    }
}

/// Is this a strategy id/alias the gateway will honour as written
/// (canonical or legacy-stored)?
pub fn is_known_strategy(s: &str) -> bool {
    try_normalize_strategy(s).is_some()
}

/// Every canonical spelling, for validation error messages.
pub fn accepted_strategy_names() -> String {
    STRATEGIES.join("|")
}

/// Unknown names fall back to `priority` here on purpose: this is the
/// *stored-config* path (combos.json / omniroute.toml written before
/// write-time validation, or by hand), and a bad stored name must warn at
/// load and keep the gateway booting, never fail startup. New writes are
/// rejected earlier via [`strategy_write_error`], and a named combo
/// whose stored strategy is unknown fails explicitly at resolve time
/// (see `unknown_strategy_combo`).
pub fn normalize_strategy(s: &str) -> &'static str {
    try_normalize_strategy(s).unwrap_or("priority")
}

/// Whether a strategy id/alias keeps a fixed candidate order (the
/// dashboard's "deterministic" category) rather than scoring candidates.
pub fn is_deterministic_strategy(s: &str) -> bool {
    matches!(normalize_strategy(s), "priority" | "round-robin")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub provider: String,
    pub model: String,
    /// which combo (if any) produced this candidate
    pub combo: Option<String>,
    /// priority position (lower first)
    pub position: usize,
    /// weight for the `weighted` strategy (combo syntax: "openai=2")
    pub weight: f64,
    /// The candidate came from the scored free roster (`auto/best-free` /
    /// `auto/free` or a combo that expands one). That order *is* the ranking,
    /// so the enclosing combo's strategy must not rotate/shuffle it — but only
    /// this step is locked, never the whole combo (see `order_candidates`).
    pub order_locked: bool,
    /// Display label carried by the dashboard step (`label`, steps.ts@v3.8.55).
    pub label: Option<String>,
    /// Hidden combo member: dispatched when the chain reaches it, never
    /// advertised through /v1/models.
    pub hidden: bool,
    /// `fallbackOnlyOnQuotaExhaustion` (steps.ts@v3.8.55): a protected target
    /// that is only tried once an earlier candidate ran out of quota.
    pub quota_only: bool,
    /// Why the `decision` strategy ranked this candidate where it did
    /// (`decision:code+tools+free`), stamped during ordering and copied into
    /// the request log/history `selection_reason`. `None` for every other
    /// strategy and for fail-open decision ordering with no request features.
    pub decision_reason: Option<String>,
    /// Per-step account pin (`connection_id` on the dashboard step): only
    /// this managed connection may serve the candidate. `None` = any
    /// account of the provider, chosen by smart selection as before.
    pub pinned_connection_id: Option<String>,
    /// Per-step account subset (`allowed_connection_ids` on the dashboard
    /// step): only these managed connections may serve the candidate,
    /// smart selection choosing among them. Empty = unrestricted. When
    /// both a pin and a subset reach one candidate (nested steps of
    /// different kinds), both must be satisfied.
    pub allowed_connection_ids: Vec<String>,
    /// Expansion hit MAX_EXPANDED_CANDIDATES: declared tail steps
    /// were dropped. Surfaced to the client, never silent.
    pub expansion_truncated: bool,
    /// Lane-truth partition promoted this candidate over a blocked
    /// candidate that preceded it in strategy order: serving from
    /// it is fallback, even though the blocked head was never
    /// attempted this request.
    pub promoted_over_blocked: bool,
}

impl Candidate {
    /// May this managed connection serve the candidate? The pin (if any)
    /// and the subset (if non-empty) both apply.
    pub fn account_allowed(&self, connection_id: &str) -> bool {
        self.pinned_connection_id
            .as_deref()
            .is_none_or(|pin| pin == connection_id)
            && (self.allowed_connection_ids.is_empty()
                || self
                    .allowed_connection_ids
                    .iter()
                    .any(|id| id == connection_id))
    }

    /// Is the candidate restricted to specific account(s) at all?
    pub fn account_restricted(&self) -> bool {
        self.pinned_connection_id.is_some() || !self.allowed_connection_ids.is_empty()
    }

    /// Stable candidate identity for lane truth, probe claims and
    /// Retry-After pairing: provider + model + the exact account
    /// restriction. Sibling pins on one provider/model are distinct
    /// candidates; exact duplicates share one identity (and one
    /// probe). Length-prefixed so delimiter-bearing ids cannot
    /// collide across fields.
    pub fn identity(&self) -> String {
        fn field(out: &mut String, value: &str) {
            out.push_str(&value.len().to_string());
            out.push(':');
            out.push_str(value);
            out.push(';');
        }
        let mut allowed: Vec<&str> = self
            .allowed_connection_ids
            .iter()
            .map(String::as_str)
            .collect();
        allowed.sort_unstable();
        allowed.dedup();
        let mut out = String::new();
        field(&mut out, &self.provider);
        field(&mut out, &self.model);
        field(&mut out, self.pinned_connection_id.as_deref().unwrap_or(""));
        for id in allowed {
            field(&mut out, id);
        }
        out.push(if self.quota_only { 'q' } else { '-' });
        out
    }
}

/// Round-robin cursors, one per combo (keyed by combo name, or by the
/// candidate-list fingerprint for ad-hoc ordering). A single shared cursor
/// made alternating combos starve each other exactly ([100,0]/[0,100])
/// and froze nested round-robin blocks.
static RR_COUNTERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, u64>>> =
    std::sync::OnceLock::new();

fn next_rr_offset(cursor_key: &str, n: u64) -> u64 {
    let counters =
        RR_COUNTERS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut counters = counters.lock().unwrap_or_else(|e| e.into_inner());
    if counters.len() > 4096 && !counters.contains_key(cursor_key) {
        // Evict one, not all: clearing reset every combo's rotation.
        if let Some(victim) = counters.keys().next().cloned() {
            counters.remove(&victim);
        }
    }
    let counter = counters.entry(cursor_key.to_string()).or_insert(0);
    let offset = *counter % n.max(1);
    *counter = counter.wrapping_add(1);
    offset
}

// True while an *introspection* read resolves a chain (dashboard GETs).
//
// Ordering has side effects: `round-robin` advances a process-wide cursor and
// `random`/`p2c`/`weighted` roll the dice, so a dashboard poll used to move
// where the next real request would start — a read-only page changing routing
// state, twice per combo per refresh. A guard around those reads makes them
// pure and the displayed chain stable.
thread_local! {
    static PREVIEW: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Suppresses cursor advancement and shuffling for the duration of a read.
#[must_use = "the guard restores the flag on drop"]
pub struct PreviewGuard {
    previous: bool,
}

impl PreviewGuard {
    pub fn enter() -> Self {
        let previous = PREVIEW.with(|p| {
            let was = p.get();
            p.set(true);
            was
        });
        Self { previous }
    }
}

impl Drop for PreviewGuard {
    fn drop(&mut self) {
        PREVIEW.with(|p| p.set(self.previous));
    }
}

fn preview_only() -> bool {
    PREVIEW.with(|p| p.get())
}

// ---------------------------------------------------------------------------
// Request-size fit
// ---------------------------------------------------------------------------

/// How big the incoming request is, so an `auto/*` router can skip — and
/// within a provider choose — models that cannot hold it.
///
/// The single source of truth for the arithmetic: `chat_core` fits candidates
/// with these helpers before dispatch, and `auto_candidates` uses the same
/// ones while *building* a candidate list, so the two can never disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestFit {
    pub prompt_tokens: i64,
    pub output_tokens: i64,
}

impl RequestFit {
    /// Nothing to judge (a request with no measurable text and no cap).
    pub fn is_empty(&self) -> bool {
        self.prompt_tokens <= 0 && self.output_tokens <= 0
    }
}

/// Output tokens a candidate must actually reserve: the client's declared cap
/// is a request for generation room, not a demand that every candidate reserve
/// it, so it is clamped to that candidate's own ceiling.
pub fn candidate_output_tokens(requested_output: i64, candidate_cap: i64) -> i64 {
    if candidate_cap > 0 && requested_output > candidate_cap {
        candidate_cap
    } else {
        requested_output.max(0)
    }
}

/// Context tokens `candidate` needs: prompt plus its own effective output
/// reservation.
pub fn candidate_required_context_tokens(
    prompt: i64,
    requested_output: i64,
    candidate_cap: i64,
) -> i64 {
    prompt
        .saturating_add(candidate_output_tokens(requested_output, candidate_cap))
        .max(0)
}

/// Can this provider/model hold the request? `true` when no fit was supplied —
/// an unknown size must never disqualify a candidate.
pub fn candidate_fits(
    state: &AppState,
    provider: &str,
    model: &str,
    fit: Option<RequestFit>,
) -> bool {
    let Some(fit) = fit.filter(|f| !f.is_empty()) else {
        return true;
    };
    let caps = state.capabilities_for_model(provider, model);
    caps.context_window
        >= candidate_required_context_tokens(
            fit.prompt_tokens,
            fit.output_tokens,
            caps.max_output_tokens,
        )
}

/// Approximate relative unit cost used by `cost-optimized`.
pub(crate) fn provider_cost(provider: &str) -> u64 {
    match provider {
        "ollama" | "lmstudio" | "vllm" => 0,
        "groq" | "deepseek" | "glm" | "kimi" | "zai" | "ollama-cloud" | "dashscope" => 1,
        "openai" | "anthropic" | "gemini" | "openrouter" | "xai" | "mistral" | "together"
        | "fireworks" => 2,
        _ => 1,
    }
}

// ---------------------------------------------------------------------------
// Decision router (`decision` strategy)
// ---------------------------------------------------------------------------

/// Content signals extracted from one request, used only by the opt-in
/// `decision` combo strategy.
///
/// Deliberate divergence from the TS gateway: TS `decisionStrategy` /
/// `comboModelDecider` spends an extra model call on every routed request to
/// pick the target. This fork's operator runs mostly free models and is
/// cost-sensitive, so an extra call would spend the very quota the router is
/// meant to save (and add its latency to every request). The decision here
/// is deterministic local scoring over these signals and the candidate
/// capabilities the gateway already knows — no model call, no new latency
/// class, and the same request always orders the same way. See
/// catchup/TS-PARITY.md row 2.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestFeatures {
    pub has_tools: bool,
    pub needs_vision: bool,
    pub needs_pdf: bool,
    pub code: bool,
    pub reasoning: bool,
    /// A substantial share of the sampled text is in a non-Latin script.
    /// Recorded for the decision reason only: there is no per-model language
    /// capability data to score against, so it never moves the order
    /// (fail-open rather than a guessed family preference).
    pub non_latin_script: bool,
    pub prompt_tokens: i64,
    pub output_tokens: i64,
}

impl RequestFeatures {
    /// Is there anything to decide *on*? With no signal the strategy fails
    /// open to `smart` ordering instead of inventing a preference.
    pub fn has_signal(&self) -> bool {
        self.has_tools
            || self.needs_vision
            || self.needs_pdf
            || self.code
            || self.reasoning
            || self.non_latin_script
            || self.prompt_tokens >= LONG_CONTEXT_TOKENS
    }
}

/// Prompt size at which context headroom starts earning score.
pub const LONG_CONTEXT_TOKENS: i64 = 16_000;

/// Extract [`RequestFeatures`] from a request body (OpenAI / Claude /
/// Responses shapes). Bounded walk: at most ~20k JSON nodes and a 64 KiB
/// text sample, so a huge history cannot make routing itself expensive.
/// Anything unrecognised simply yields no signal (fail-open).
pub fn request_features(
    body: &serde_json::Value,
    reasoning_effort: Option<&str>,
    fit: Option<RequestFit>,
) -> RequestFeatures {
    use serde_json::Value;
    let mut features = RequestFeatures {
        prompt_tokens: fit.map(|f| f.prompt_tokens).unwrap_or(0),
        output_tokens: fit.map(|f| f.output_tokens).unwrap_or(0),
        ..Default::default()
    };
    if reasoning_effort.is_some_and(|e| !e.trim().is_empty() && e != "none") {
        features.reasoning = true;
    }
    if body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|e| !e.is_empty() && e != "none")
        || body
            .pointer("/reasoning/effort")
            .and_then(Value::as_str)
            .is_some_and(|e| !e.is_empty() && e != "none")
        || body
            .pointer("/thinking/type")
            .and_then(Value::as_str)
            .is_some_and(|t| t == "enabled" || t == "adaptive")
        || body
            .get("reasoning_budget")
            .and_then(Value::as_i64)
            .is_some_and(|b| b > 0)
    {
        features.reasoning = true;
    }
    if body
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|t| !t.is_empty())
        || body.get("tool_choice").is_some_and(|t| !t.is_null())
    {
        features.has_tools = true;
    }

    let mut sample = String::new();
    let mut stack: Vec<(&Value, Option<&str>)> = vec![(body, None)];
    let mut nodes = 0usize;
    while let Some((value, key)) = stack.pop() {
        nodes += 1;
        if nodes > 20_000 {
            break;
        }
        match value {
            Value::Object(map) => {
                if map.contains_key("tool_calls") || map.contains_key("function_call") {
                    features.has_tools = true;
                }
                if matches!(
                    map.get("role").and_then(Value::as_str),
                    Some("tool" | "function")
                ) {
                    features.has_tools = true;
                }
                match map.get("type").and_then(Value::as_str) {
                    Some("image_url" | "image" | "input_image") => features.needs_vision = true,
                    Some("file" | "input_file" | "document") => features.needs_pdf = true,
                    Some("tool_use" | "tool_result" | "function_call" | "function_call_output") => {
                        features.has_tools = true
                    }
                    _ => {}
                }
                for (k, v) in map {
                    stack.push((v, Some(k.as_str())));
                }
            }
            Value::Array(values) => {
                for v in values {
                    stack.push((v, key));
                }
            }
            Value::String(text) => match key {
                Some("content" | "text" | "input" | "instructions" | "system") => {
                    if sample.len() < 65_536 {
                        // Byte-slicing at the 64KiB cap panics when the cut
                        // lands inside a multi-byte char; floor to a boundary.
                        let mut end = text.len().min(65_536 - sample.len());
                        while end > 0 && !text.is_char_boundary(end) {
                            end -= 1;
                        }
                        sample.push_str(&text[..end]);
                        sample.push('\n');
                    }
                }
                Some("name") => {
                    // Agentic coding tools are the strongest code signal an
                    // agent client sends, often with no code in the text yet.
                    let name = text.to_ascii_lowercase();
                    if [
                        "bash",
                        "shell",
                        "terminal",
                        "exec",
                        "edit",
                        "write",
                        "patch",
                        "apply",
                        "read_file",
                        "grep",
                        "glob",
                    ]
                    .iter()
                    .any(|marker| name.contains(marker))
                    {
                        features.code = true;
                        features.has_tools = true;
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    if !features.code && !sample.is_empty() {
        let lower = sample.to_ascii_lowercase();
        let markers = [
            "fn ",
            "def ",
            "class ",
            "import ",
            "#include",
            "function ",
            "const ",
            "let ",
            "public static",
            "=>",
            "();",
            "</",
            "select ",
            "git ",
            "cargo ",
            "npm ",
            "traceback",
            "stack trace",
            "compile",
        ];
        let hits = markers.iter().filter(|m| lower.contains(**m)).count();
        features.code = lower.contains("```") || hits >= 2;
    }
    let (mut alpha, mut non_latin) = (0usize, 0usize);
    for ch in sample.chars() {
        if ch.is_alphabetic() {
            alpha += 1;
            if ch > '\u{24f}' {
                non_latin += 1;
            }
        }
    }
    features.non_latin_script = alpha >= 20 && non_latin * 5 > alpha;
    features
}

/// The candidate-side inputs to decision scoring, separated from
/// [`Candidate`] so scoring is a pure function that unit tests can drive
/// without an `AppState`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecisionProfile {
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub supports_vision: bool,
    pub supports_pdf: bool,
    pub supports_reasoning: bool,
    /// Retained list pricing (`None` = unknown, scores neutral). Resolved
    /// by [`model_cost`]: catalog pricing first, then a `-free` id, then
    /// local inference as explicit zero.
    pub cost: Option<crate::model_catalog::ModelCost>,
    /// Artificial Analysis quality indices, when the operator opted in
    /// (own API key configured) and this model matched the cached
    /// snapshot. `None` — feature off, unmatched, or unmeasured — scores
    /// exactly neutral. See `crate::aa_quality`.
    pub quality: Option<crate::aa_quality::AaQuality>,
    pub load: i64,
    pub coding_name: bool,
    pub small_tier: bool,
}

/// One candidate's decision verdict. `eligible == false` means a hard
/// requirement (vision/PDF modality, context window) is unmet: such
/// candidates sort behind every eligible one but are never dropped, so an
/// all-ineligible chain still dispatches in score order and the upstream /
/// the caller's modality check reports the honest error (fail-open).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionVerdict {
    pub eligible: bool,
    pub score: i64,
    pub reasons: Vec<&'static str>,
}

/// Model-id tokens that mark a coding-tuned model. There is no coding
/// capability field in the catalog, so the id is the only signal; it is a
/// soft score input, never a filter.
pub fn coding_model_name(model: &str) -> bool {
    model
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| {
            matches!(
                token,
                "code" | "coder" | "coding" | "codex" | "codestral" | "devstral" | "starcoder"
            ) || token.starts_with("coder")
        })
}

/// Model-id tokens that mark a small/fast tier, penalised only when the
/// request asks for code, tools, or reasoning.
pub fn small_tier_model_name(model: &str) -> bool {
    model
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| matches!(token, "mini" | "nano" | "lite" | "small" | "tiny"))
}

/// The decision router's cost term for one candidate.
///
/// Free dominates: explicit zero pricing earns +50, more than any single
/// capability match and at least 35 clear of the cheapest paid bonus, so a
/// paid model only leads when it is eligible and the free ones are not
/// (vision/context), or when several matches stack (coding + reasoning +
/// tools). Priced models score on a log scale over the blended price (see
/// [`crate::model_catalog::ModelCost::blended_per_1m`]: 75% cache-aware
/// input / 25% output) — $0.50/1M blended is neutral, each 10x step costs
/// 12 points, clamped to [-40, +15] so a near-free paid model is favoured
/// but never mistaken for free, and a frontier-priced one is pushed back
/// without becoming unreachable. Unknown pricing (no catalog row, partial
/// figures, or a legacy known-paid row without amounts) is exactly neutral:
/// missing data must neither reward nor punish a candidate.
pub fn decision_cost_score(
    cost: Option<&crate::model_catalog::ModelCost>,
) -> (i64, Option<&'static str>) {
    let Some(cost) = cost else {
        return (0, None);
    };
    if cost.free_verdict() == Some(true) {
        return (50, Some("free"));
    }
    let Some(blended) = cost.blended_per_1m().filter(|blended| *blended > 0.0) else {
        return (0, None);
    };
    let score = (-12.0 * (blended / 0.5).log10()).round() as i64;
    let score = score.clamp(-40, 15);
    let reason = if score > 0 {
        Some("cheap")
    } else if score <= -12 {
        Some("pricey")
    } else {
        None
    };
    (score, reason)
}

/// Score one candidate for one request. Pure and deterministic.
///
/// Hard requirements gate eligibility, never existence. Load reuses the
/// existing candidate-ordering health input (in-flight count, as
/// `smart`/`least-used` use); per-account quota headroom stays with account
/// selection (`admit_account`), which already scores it after this ordering.
pub fn decision_score(features: &RequestFeatures, profile: &DecisionProfile) -> DecisionVerdict {
    let mut eligible = true;
    let mut score: i64 = 0;
    let mut reasons: Vec<&'static str> = Vec::new();

    if features.needs_vision {
        if profile.supports_vision {
            score += 20;
            reasons.push("vision");
        } else {
            eligible = false;
            reasons.push("no-vision");
        }
    }
    if features.needs_pdf {
        if profile.supports_pdf {
            score += 20;
            reasons.push("pdf");
        } else {
            eligible = false;
            reasons.push("no-pdf");
        }
    }
    let required = candidate_required_context_tokens(
        features.prompt_tokens,
        features.output_tokens,
        profile.max_output_tokens,
    );
    if features.prompt_tokens > 0 && profile.context_window > 0 {
        if profile.context_window < required {
            eligible = false;
            reasons.push("context-too-small");
        } else if features.prompt_tokens >= LONG_CONTEXT_TOKENS {
            // Headroom, not just fit: a window the request nearly fills is
            // one long reply away from failing mid-conversation.
            score += if profile.context_window >= required.saturating_mul(4) {
                15
            } else if profile.context_window >= required.saturating_mul(2) {
                10
            } else {
                5
            };
            reasons.push("long-context");
        }
    }
    // Unknown window (<= 0) is missing data, not a small window: fail open.

    let (cost_score, cost_reason) = decision_cost_score(profile.cost.as_ref());
    score += cost_score;
    if let Some(reason) = cost_reason {
        reasons.push(reason);
    }
    // Quality term (opt-in Artificial Analysis data): coding index for
    // code, agentic for tools, intelligence otherwise; unmatched models
    // are neutral. Recorded as `aa-quality` / `aa-quality-low` so the
    // request log shows when benchmark data moved the order.
    let (quality_score, quality_reason) =
        crate::aa_quality::quality_score(features.code, features.has_tools, profile.quality);
    score += quality_score;
    if let Some(reason) = quality_reason {
        reasons.push(reason);
    }
    if features.code {
        if profile.coding_name {
            score += 35;
            reasons.push("code");
        }
        if profile.supports_reasoning {
            score += 10;
        }
    }
    if features.has_tools {
        // No supports-tools capability exists in the catalog; reasoning
        // support and a roomy window are the available proxies for reliable
        // tool calling. Soft score only, never a filter.
        let mut tools_score = 0;
        if profile.supports_reasoning {
            tools_score += 10;
        }
        if profile.context_window >= 128_000 {
            tools_score += 5;
        }
        if tools_score > 0 {
            score += tools_score;
            reasons.push("tools");
        }
    }
    if features.reasoning {
        if profile.supports_reasoning {
            score += 35;
            reasons.push("reasoning");
        } else {
            score -= 20;
        }
    }
    if (features.code || features.has_tools || features.reasoning) && profile.small_tier {
        score -= 15;
    }
    score -= profile.load.clamp(0, 6) * 5;
    if reasons.is_empty() {
        reasons.push("fallback");
    }
    DecisionVerdict {
        eligible,
        score,
        reasons,
    }
}

fn decision_profile(state: &AppState, candidate: &Candidate) -> DecisionProfile {
    // capabilities_for_model includes discovery metadata and operator
    // capability overrides, so a corrected window/modality changes the
    // decision exactly as it changes every other ordering.
    let caps = state.capabilities_for_model(&candidate.provider, &candidate.model);
    DecisionProfile {
        context_window: caps.context_window,
        max_output_tokens: caps.max_output_tokens,
        supports_vision: caps.supports_vision,
        supports_pdf: caps.supports_pdf,
        supports_reasoning: caps.supports_reasoning,
        cost: model_cost(&candidate.provider, &candidate.model),
        // Quality only when the operator opted in with their own key; a
        // snapshot left on disk after the key is removed must not keep
        // steering routing.
        quality: state
            .config
            .aa_api_key
            .as_ref()
            .and_then(|_| crate::aa_quality::lookup(&candidate.model)),
        load: state
            .circuits
            .inflight_for_model(&candidate.provider, &candidate.model),
        coding_name: coding_model_name(&candidate.model),
        small_tier: small_tier_model_name(&candidate.model),
    }
}

/// Does any defined combo use `decision`? Lets the request path skip feature
/// extraction entirely when the strategy is not in use anywhere (the
/// default), so non-decision traffic pays nothing for this feature.
pub fn any_decision_combo(state: &AppState) -> bool {
    normalize_strategy(&state.default_combo_strategy()) == "decision"
        || state.combos.list().iter().filter(|c| c.enabled).any(|c| {
            c.strategy
                .as_deref()
                .is_some_and(|s| normalize_strategy(s) == "decision")
        })
        || state.config.combos.iter().any(|c| {
            c.strategy
                .as_deref()
                .is_some_and(|s| normalize_strategy(s) == "decision")
        })
}

/// One step of a combo after expansion: a leaf target, one `auto/*`
/// candidate, or a whole nested combo whose own strategy has already ordered
/// its members. The enclosing strategy orders these blocks and never splits
/// one, so a nested `round-robin` keeps rotating inside its block instead of
/// being flattened away.
#[derive(Debug, Clone)]
struct StepGroup {
    candidates: Vec<Candidate>,
    /// Block weight for the `weighted` strategy (the summed member weights).
    weight: f64,
    /// The block's internal order is a ranking (the scored free roster) and
    /// must not be rotated or shuffled by the enclosing strategy.
    order_locked: bool,
}

/// Roster inputs for lane truth, snapshotted once per listing call.
///
/// Judging every candidate of every combo in combo health / studio
/// repaid the same per-provider scans per candidate: `accounts_for`
/// clones the provider's whole pool (credentials included),
/// `config_credential_available` walks the whole registry through
/// `providers_with_keys` for every account-less candidate, the free
/// lane re-unions both Zen alias pools, and a no-lane pin reason
/// linear-scans + clones a whole connection row. Candidates sharing
/// a provider (the common case: many models, overlapping combos)
/// paid all of that again for the identical roster.
///
/// One snapshot per call caches exactly those roster verdicts, lazily
/// per provider/connection actually judged. Live gates — circuit,
/// model ban/cooldown, quota, pacing, rate queue, free-lane
/// budget/denial, subscription reading — are NOT cached: every
/// candidate still judges them fresh, so a gate that trips mid-poll
/// is named by the next candidate exactly as before. The only
/// verdict a snapshot can change is one a concurrent roster/config
/// edit lands in the middle of the same poll; that poll then answers
/// from one consistent roster instead of mixing two, and the next
/// poll is fresh. Dispatch/single-candidate callers keep the old
/// behaviour: their wrappers build a throwaway snapshot per call.
pub struct CandidateTruthSnapshot {
    inner: std::cell::RefCell<CandidateTruthSnapshotInner>,
}

#[derive(Default)]
struct CandidateTruthSnapshotInner {
    accounts: std::collections::HashMap<
        String,
        std::rc::Rc<Vec<crate::state::AccountCredential>>,
    >,
    config_credential: std::collections::HashMap<String, bool>,
    free_lane_accounts: Option<std::rc::Rc<Vec<crate::state::AccountCredential>>>,
    connections: std::collections::HashMap<String, Option<ConnectionFacts>>,
}

/// The connection fields a no-lane reason judges, without cloning
/// the whole connection row (synced model lists included) per pin.
#[derive(Clone)]
struct ConnectionFacts {
    provider: String,
    enabled: bool,
    free_lane_account: bool,
}

impl CandidateTruthSnapshot {
    pub fn new() -> Self {
        Self {
            inner: std::cell::RefCell::new(CandidateTruthSnapshotInner::default()),
        }
    }

    fn accounts(
        &self,
        state: &AppState,
        provider: &str,
    ) -> std::rc::Rc<Vec<crate::state::AccountCredential>> {
        if let Some(accounts) = self.inner.borrow().accounts.get(provider) {
            return accounts.clone();
        }
        let accounts = std::rc::Rc::new(state.accounts_for(provider));
        self.inner
            .borrow_mut()
            .accounts
            .insert(provider.to_string(), accounts.clone());
        accounts
    }

    fn config_credential_available(&self, state: &AppState, provider: &str) -> bool {
        if let Some(available) = self.inner.borrow().config_credential.get(provider) {
            return *available;
        }
        let available = state.config_credential_available(provider);
        self.inner
            .borrow_mut()
            .config_credential
            .insert(provider.to_string(), available);
        available
    }

    fn free_lane_accounts(
        &self,
        state: &AppState,
    ) -> std::rc::Rc<Vec<crate::state::AccountCredential>> {
        if let Some(accounts) = &self.inner.borrow().free_lane_accounts {
            return accounts.clone();
        }
        let accounts =
            std::rc::Rc::new(crate::opencode_free_budget::free_lane_accounts(state));
        self.inner.borrow_mut().free_lane_accounts = Some(accounts.clone());
        accounts
    }

    fn connection(&self, state: &AppState, id: &str) -> Option<ConnectionFacts> {
        if let Some(facts) = self.inner.borrow().connections.get(id) {
            return facts.clone();
        }
        let facts = state
            .provider_connections
            .get(id)
            .map(|connection| ConnectionFacts {
                provider: connection.provider,
                enabled: connection.enabled,
                free_lane_account: connection.free_lane_account,
            });
        self.inner
            .borrow_mut()
            .connections
            .insert(id.to_string(), facts.clone());
        facts
    }

}

impl Default for CandidateTruthSnapshot {
    fn default() -> Self {
        Self::new()
    }
}

/// One dispatch lane of a candidate: a managed account the step
/// allows, the config/env credential, or the free lane's public
/// credential. Dispatch, skip reasons, combo health and Retry-After
/// all judge these lanes — never the bare provider key while managed
/// accounts exist, and never a sibling the pin/subset forbids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateLane {
    pub connection_id: Option<String>,
    /// Account label the free-lane denial map keys on; `None` for
    /// config/anonymous lanes.
    pub account_label: Option<String>,
    pub quota_key: String,
    pub circuit_key: String,
    /// Free-lane budget bucket (credential x egress) for lanes the
    /// free-lane planner produced; `None` for ordinary lanes. One
    /// lane per planned credential/egress, exactly as dispatch
    /// rotates them.
    pub free_bucket: Option<String>,
}

/// Stable lane identity from its keys, for Retry-After pairing
/// and dispatch draw filtering.
pub fn lane_id_for(quota_key: &str, circuit_key: &str, free_bucket: Option<&str>) -> String {
    format!(
        "{}:{};{}:{};{}:{}",
        quota_key.len(),
        quota_key,
        circuit_key.len(),
        circuit_key,
        free_bucket.unwrap_or("").len(),
        free_bucket.unwrap_or("")
    )
}

impl CandidateLane {
    pub fn lane_id(&self) -> String {
        lane_id_for(
            &self.quota_key,
            &self.circuit_key,
            self.free_bucket.as_deref(),
        )
    }
}

pub fn is_free_lane_candidate(candidate: &Candidate) -> bool {
    crate::opencode_free::is_free_lane_provider(&candidate.provider)
        && crate::opencode_free::free_lane_eligible(&candidate.model, &candidate.provider)
}

pub fn candidate_lanes(state: &AppState, candidate: &Candidate) -> Vec<CandidateLane> {
    candidate_lanes_in(state, candidate, &CandidateTruthSnapshot::new())
}

fn candidate_lanes_in(
    state: &AppState,
    candidate: &Candidate,
    snapshot: &CandidateTruthSnapshot,
) -> Vec<CandidateLane> {
    if !state.registry.contains(&candidate.provider) {
        return Vec::new();
    }
    if is_free_lane_candidate(candidate) {
        // Free-lane truth is the dispatch planner's, not the account
        // list's: opt-in off strips the candidate entirely; only
        // designated accounts (either Zen alias) plus the anonymous
        // credential the mode allows are lanes — an undesignated
        // paid account beside them must not make the candidate read
        // serviceable, and a designated account under the other
        // alias must not read missing. A restricted step keeps only
        // its own planned credentials (never anonymous).
        if !state.free_lane_enabled() {
            return Vec::new();
        }
        let mode = state.config.opencode_free_credential_mode;
        let now = crate::time::now_ms_u128();
        return crate::opencode_free_budget::lane_plan_credentials_with_accounts(
            state,
            &candidate.provider,
            &candidate.model,
            mode,
            now,
            &snapshot.free_lane_accounts(state),
        )
        .into_iter()
        .filter(|credential| match &credential.account {
            Some(account) => candidate.account_allowed(&account.connection_id),
            None => !candidate.account_restricted(),
        })
        .map(|credential| {
            let (connection_id, account_label, quota_key, circuit_key) =
                match &credential.account {
                    Some(account) => (
                        Some(account.connection_id.clone()),
                        Some(account.label()),
                        account.quota_key(&candidate.provider),
                        account.circuit_key(&candidate.provider),
                    ),
                    None => (
                        None,
                        None,
                        candidate.provider.clone(),
                        candidate.provider.clone(),
                    ),
                };
            CandidateLane {
                connection_id,
                account_label,
                quota_key,
                circuit_key,
                free_bucket: Some(credential.bucket),
            }
        })
        .collect();
    }
    let accounts = snapshot.accounts(state, &candidate.provider);
    let mut lanes: Vec<CandidateLane> = accounts
        .iter()
        .filter(|account| candidate.account_allowed(&account.connection_id))
        .map(|account| CandidateLane {
            connection_id: Some(account.connection_id.clone()),
            account_label: Some(account.label()),
            quota_key: account.quota_key(&candidate.provider),
            circuit_key: account.circuit_key(&candidate.provider),
            free_bucket: None,
        })
        .collect();
    if candidate.account_restricted() {
        return lanes;
    }
    if lanes.is_empty() && snapshot.config_credential_available(state, &candidate.provider) {
        lanes.push(CandidateLane {
            connection_id: None,
            account_label: None,
            quota_key: candidate.provider.clone(),
            circuit_key: candidate.provider.clone(),
            free_bucket: None,
        });
    }
    lanes
}

/// Why a candidate has no dispatch lane at all, in operator words.
pub fn candidate_no_lane_reason(state: &AppState, candidate: &Candidate) -> String {
    candidate_no_lane_reason_in(state, candidate, &CandidateTruthSnapshot::new())
}

fn candidate_no_lane_reason_in(
    state: &AppState,
    candidate: &Candidate,
    snapshot: &CandidateTruthSnapshot,
) -> String {
    if !state.registry.contains(&candidate.provider) {
        return format!("unknown provider {}", candidate.provider);
    }
    // Free-lane reasons first: the generic pin branch below returned
    // "unavailable" for a pinned undesignated account, so the
    // designated/public-mode wording here was dead code and the
    // operator never learned why the pin could not serve.
    if is_free_lane_candidate(candidate) {
        if let Some(pin) = &candidate.pinned_connection_id {
            if !candidate.allowed_connection_ids.is_empty()
                && !candidate.allowed_connection_ids.iter().any(|id| id == pin)
            {
                return format!("pinned connection {pin} is outside the allowed subset");
            }
        }
        if !state.free_lane_enabled() {
            return "free lane is not opted in".to_string();
        }
        let mode = state.config.opencode_free_credential_mode;
        // Consent suspension removes every keyed lane; a restricted
        // step has no anonymous substitute, so name the suspension
        // instead of blaming the credential.
        if candidate.account_restricted()
            && crate::opencode_free::consent_gate_active(crate::time::now_ms_u128())
        {
            return "free-lane keyed path is suspended by the workspace consent gate;                     a restricted step cannot fall back to the anonymous credential"
                .to_string();
        }
        if let Some(pin) = &candidate.pinned_connection_id {
            return match snapshot.connection(state, pin) {
                None => format!("pinned connection {pin} does not exist"),
                Some(connection) if !connection.free_lane_account => {
                    format!("pinned connection {pin} is not a designated free-lane account")
                }
                Some(_) if mode == crate::opencode_free_budget::CredentialMode::Public => {
                    format!("pinned connection {pin} cannot serve in public credential mode")
                }
                Some(connection) if !connection.enabled => {
                    format!("pinned connection {pin} is disabled")
                }
                Some(_) => {
                    format!("pinned connection {pin} has no usable free-lane credential")
                }
            };
        }
        if !candidate.allowed_connection_ids.is_empty() {
            let any_designated = candidate.allowed_connection_ids.iter().any(|id| {
                snapshot
                    .connection(state, id)
                    .is_some_and(|connection| connection.free_lane_account)
            });
            if !any_designated {
                return "none of the allowed connections is a designated free-lane account"
                    .to_string();
            }
            if mode == crate::opencode_free_budget::CredentialMode::Public {
                return "designated free-lane accounts cannot serve in public credential mode"
                    .to_string();
            }
            return "none of the allowed designated free-lane accounts has a usable credential"
                .to_string();
        }
        if mode == crate::opencode_free_budget::CredentialMode::Key {
            // A designated account with no usable key is not "no
            // designated account": key mode still refuses the
            // anonymous fallback while it exists, and the operator
            // fix is the credential, not the designation.
            if snapshot.free_lane_accounts(state).is_empty() {
                return "key credential mode with no designated free-lane account".to_string();
            }
            return "key credential mode: designated free-lane account(s) have no usable credential"
                .to_string();
        }
        return "free lane has no dispatchable credential".to_string();
    }
    if let Some(pin) = &candidate.pinned_connection_id {
        if !candidate.allowed_connection_ids.is_empty()
            && !candidate.allowed_connection_ids.iter().any(|id| id == pin)
        {
            return format!("pinned connection {pin} is outside the allowed subset");
        }
        return match snapshot.connection(state, pin) {
            None => format!("pinned connection {pin} does not exist"),
            Some(connection) if connection.provider != candidate.provider => format!(
                "pinned connection {pin} belongs to provider {}, not {}",
                connection.provider, candidate.provider
            ),
            Some(connection) if !connection.enabled => {
                format!("pinned connection {pin} is disabled")
            }
            Some(_) => format!("pinned connection {pin} is unavailable"),
        };
    }
    if !candidate.allowed_connection_ids.is_empty() {
        return format!(
            "none of the {} allowed connections is an enabled {} account",
            candidate.allowed_connection_ids.len(),
            candidate.provider
        );
    }
    format!(
        "no connection or credential configured for provider '{}'; add a connection for it first",
        candidate.provider
    )
}

/// Subscription-quota exhaustion reading: `None` = not exhausted
/// (or no fresh reading), `Some(Some(wait))` = exhausted with a
/// known reset, `Some(None)` = exhausted, reset unknown.
fn subscription_reading_wait(
    reading: Option<std::sync::Arc<crate::opencode_quota::Usage>>,
    now: u128,
) -> Option<Option<i64>> {
    let window = reading
        .as_deref()
        .filter(|usage| usage.fresh(now))
        .and_then(|usage| usage.exhausted_window())?;
    Some(
        window
            .resets_at_ms
            .map(|at| at.saturating_sub(now) as i64),
    )
}

/// Subscription exhaustion for one lane: the provider-keyed reading
/// is the subscription unit for config lanes; a managed lane is
/// judged by its own credential's reading, never a sibling's.
pub fn subscription_lane_wait_ms(
    state: &AppState,
    candidate: &Candidate,
    lane: &CandidateLane,
) -> Option<Option<i64>> {
    if candidate.provider != "opencode-go"
        || is_free_model(state, &candidate.provider, &candidate.model)
    {
        return None;
    }
    // Config lanes judge the provider reading alone; only a managed
    // lane needs its account row (for the credential reading key).
    let accounts = if lane.connection_id.is_some() {
        state.accounts_for(&candidate.provider)
    } else {
        Vec::new()
    };
    subscription_lane_wait_in(candidate, lane, &accounts)
}

/// [`subscription_lane_wait_ms`] with the subscription-applies
/// verdict and the provider pool already resolved by the caller:
/// lane truth judges every lane of one candidate, and re-deriving
/// both per lane cloned the whole pool (and re-stated the free
/// catalog) once per account.
fn subscription_lane_wait_in(
    candidate: &Candidate,
    lane: &CandidateLane,
    accounts: &[crate::state::AccountCredential],
) -> Option<Option<i64>> {
    let now = crate::usage_probe::now_ms();
    // The provider-keyed reading is the tightest credential's, not
    // every credential's: it gates only the config lane it was
    // taken for. A managed lane is judged by its own credential's
    // reading alone — the provider reading beside a fresh pin
    // hard-skipped exactly the account that could serve.
    if lane.connection_id.is_none() {
        return subscription_reading_wait(
            crate::usage_probe::snapshot_for(&candidate.provider),
            now,
        );
    }
    let connection_id = lane.connection_id.as_deref()?;
    let account = accounts.iter().find(|account| {
        account.connection_id == connection_id
            && candidate.account_allowed(&account.connection_id)
    })?;
    let key = account.api_key.as_deref().filter(|k| !k.trim().is_empty())?;
    subscription_reading_wait(
        crate::usage_probe::snapshot_for(&crate::usage_probe::credential_id(key)),
        now,
    )
}

/// Candidate-level subscription gate, derived from lane truth:
/// exhausted only when every allowed lane is exhausted. Any lane
/// with an unknown reset keeps the gate soft (probe-eligible);
/// otherwise the wait is the earliest lane reset.
pub fn subscription_exhausted_wait_ms(
    state: &AppState,
    candidate: &Candidate,
) -> Option<Option<i64>> {
    candidate_truth(state, candidate).subscription_wait()
}

/// How one blocking component behaves at dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaneBlockClass {
    /// Dispatch queues for it inside the existing bounded windows
    /// (concurrency saturation, quota-busy, pacing/learned or
    /// rate-queue waits inside their queue budgets).
    Queueable,
    /// A half-open probe may escape it after every candidate of the
    /// normal pass failed (circuit/model cooldown, subscription
    /// window with no published reset, rate queue past max-wait).
    Soft,
    /// No probe may escape it (ban, known subscription reset, quota
    /// exhaustion, free-lane budget/gate/denial).
    Hard,
}

/// One gate blocking one lane. A lane is serviceable only when it
/// has no components at all — gates are never mixed across lanes
/// (lane A circuit-clear plus lane B quota-clear is not a lane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneComponent {
    pub wait_ms: i64,
    pub reason: &'static str,
    pub scope: &'static str,
    pub class: LaneBlockClass,
    /// The reset instant is unpublished, so `wait_ms` is a floor,
    /// never a promise (subscription window without a reset).
    pub unknown_reset: bool,
    pub limit: Option<&'static str>,
    precedence: u8,
}

impl LaneComponent {
    fn new(
        wait_ms: i64,
        reason: &'static str,
        scope: &'static str,
        class: LaneBlockClass,
        precedence: u8,
    ) -> Self {
        Self {
            wait_ms: wait_ms.max(0),
            reason,
            scope,
            class,
            unknown_reset: false,
            limit: None,
            precedence,
        }
    }
}

/// One lane's truth: its identity plus every gate blocking it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaneTruth {
    pub lane: CandidateLane,
    pub components: Vec<LaneComponent>,
}

impl LaneTruth {
    pub fn serviceable(&self) -> bool {
        self.components.is_empty()
    }

    pub fn queueable_only(&self) -> bool {
        !self.components.is_empty()
            && self
                .components
                .iter()
                .all(|c| c.class == LaneBlockClass::Queueable)
    }

    fn soft_only(&self) -> bool {
        self.components
            .iter()
            .any(|c| c.class == LaneBlockClass::Soft)
            && self
                .components
                .iter()
                .all(|c| c.class != LaneBlockClass::Hard)
    }

    pub fn hard_blocked(&self) -> bool {
        self.components
            .iter()
            .any(|c| c.class == LaneBlockClass::Hard)
    }

    /// The component that binds the lane's freeing: an unknown
    /// reset outranks every timed gate, then the longest wait,
    /// then precedence. Saturation (wait 0, frees on completion)
    /// never outranks a timed gate beside it.
    pub fn binding(&self) -> Option<&LaneComponent> {
        self.components.iter().max_by_key(|c| {
            (
                c.unknown_reset,
                c.wait_ms,
                c.precedence,
            )
        })
    }

    pub fn reason(&self) -> Option<&'static str> {
        self.binding().map(|c| c.reason)
    }

    pub fn scope(&self) -> Option<&'static str> {
        self.binding().map(|c| c.scope)
    }

    /// Longest timed wait on the lane; 0 when serviceable or when
    /// only unknown-reset/completion blocks remain.
    pub fn wait_ms(&self) -> i64 {
        self.components
            .iter()
            .map(|c| c.wait_ms)
            .max()
            .unwrap_or(0)
    }

    /// Known freeing wait: `None` when an unknown-reset component
    /// makes any number a promise the lane cannot keep.
    pub fn known_wait_ms(&self) -> Option<i64> {
        if self.serviceable() || self.components.iter().any(|c| c.unknown_reset) {
            return None;
        }
        Some(self.wait_ms())
    }

    pub fn freeing_key(&self) -> (bool, i64) {
        (
            self.components.iter().any(|c| c.unknown_reset),
            self.wait_ms(),
        )
    }

    fn component_wait(&self, reason: &str) -> Option<i64> {
        self.components
            .iter()
            .filter(|c| c.reason == reason)
            .map(|c| c.wait_ms)
            .min()
    }

    /// Legacy per-lane wait view for health rows.
    pub fn lane_wait(&self) -> CandidateLaneWait {
        CandidateLaneWait {
            wait_ms: self.wait_ms(),
            reason: self.reason(),
            scope: self.scope(),
        }
    }
}

/// What dispatch may do with a candidate right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchDisposition {
    /// A serviceable, queueable, or warm-probeable lane exists:
    /// proceed to the draw (which queues/filters per lane).
    Proceed,
    /// Only soft gates block every lane: skip now, half-open probe
    /// after the normal pass.
    SoftSkip,
    /// A hard gate blocks every lane: skip, never probe.
    HardSkip,
    /// No dispatch lane exists at all.
    NoLane,
}

/// THE lane truth for one candidate, keyed by
/// [`Candidate::identity`]. Dispatch disposition and draw filter,
/// health, skip reason, ordering rank, affinity eligibility and
/// probe eligibility all derive from this one verdict — a surface
/// that re-judges a gate on its own is a bug by construction.
#[derive(Debug, Clone)]
pub struct CandidateTruth {
    pub id: String,
    pub provider: String,
    pub model: String,
    pub quota_only: bool,
    pub lanes: Vec<LaneTruth>,
    pub no_lane_reason: Option<String>,
    /// A warm free-lane session may probe past a spent budget.
    warm_probe_possible: bool,
}

/// Stable partition: normal candidates first, quota-only
/// reserves last. A reserve unlocks only after a normal sibling
/// exhausts quota in the same request, so declaring it first
/// must not make it dead for that request.
pub fn quota_only_last_order(quota_only: &[bool]) -> Vec<usize> {
    (0..quota_only.len())
        .filter(|i| !quota_only[*i])
        .chain((0..quota_only.len()).filter(|i| quota_only[*i]))
        .collect()
}

impl CandidateTruth {
    pub fn serviceable(&self) -> bool {
        !self.quota_only && self.lanes.iter().any(|lane| lane.serviceable())
    }

    fn queueable(&self) -> bool {
        !self.quota_only && self.lanes.iter().any(|lane| lane.queueable_only())
    }

    fn warm_probeable_lane(&self, lane: &LaneTruth) -> bool {
        self.warm_probe_possible
            && !lane.components.is_empty()
            && lane.components.iter().all(|c| {
                c.reason == "free-lane-budget" || c.class == LaneBlockClass::Queueable
            })
            && lane
                .components
                .iter()
                .any(|c| c.reason == "free-lane-budget")
    }

    /// Lane disposition. Quota-only holding is the caller's
    /// reserve gate (dispatch unlocks it on quota exhaustion);
    /// the lanes themselves still judge here so an unlocked
    /// reserve can proceed. Health/skip/order/affinity exclude
    /// quota-only candidates through their own truth fields.
    pub fn disposition(&self) -> DispatchDisposition {
        if self.lanes.is_empty() {
            return DispatchDisposition::NoLane;
        }
        if self.lanes.iter().any(|lane| {
            lane.serviceable() || lane.queueable_only() || self.warm_probeable_lane(lane)
        }) {
            return DispatchDisposition::Proceed;
        }
        if self.lanes.iter().any(|lane| lane.soft_only()) {
            return DispatchDisposition::SoftSkip;
        }
        DispatchDisposition::HardSkip
    }

    /// Ordering rank: serviceable, then queueable/warm-probeable,
    /// then soft-blocked, then hard/no-lane/quota-only. Blocked
    /// lanes never outrank a lane that can serve, whatever the
    /// strategy scored them.
    pub fn order_rank(&self) -> u8 {
        if self.quota_only {
            3
        } else if self.serviceable() {
            0
        } else if self.queueable()
            || (!self.quota_only
                && self.lanes.iter().any(|lane| self.warm_probeable_lane(lane)))
        {
            1
        } else if self.disposition() == DispatchDisposition::SoftSkip {
            2
        } else {
            3
        }
    }

    /// Earliest lane to free (unknown resets last).
    pub fn earliest_lane(&self) -> Option<&LaneTruth> {
        self.lanes.iter().min_by_key(|lane| lane.freeing_key())
    }

    /// Earliest quota-exhaustion component on ANY lane, as
    /// `(wait_ms, reason, limit)`. The earliest lane's binding
    /// component alone masked quota (incl. subscription quota)
    /// behind a saturated sibling (wait 0) or a longer circuit
    /// component, so the reserve
    /// never unlocked and the terminal verdict lost its 429.
    pub fn quota_verdict(&self) -> Option<(i64, &'static str, Option<&'static str>)> {
        self.lanes
            .iter()
            .flat_map(|lane| lane.components.iter())
            .filter(|c| {
                matches!(
                    c.reason,
                    "quota-exhausted" | "free-lane-budget" | "subscription-quota"
                )
            })
            // Unknown reset (wait 0) still unlocks the reserve,
            // but a known reset on a sibling is the promiseable
            // verdict: unknown must not mask it.
            .min_by_key(|c| (c.wait_ms <= 0, c.wait_ms))
            .map(|c| (c.wait_ms, c.reason, c.limit))
    }

    pub fn wait_ms(&self) -> i64 {
        if self.serviceable() {
            return 0;
        }
        self.earliest_lane().map(|lane| lane.wait_ms()).unwrap_or(0)
    }

    /// Known wait until some lane frees, for Retry-After: `None`
    /// when a lane serves now, no lane exists, or every blocked
    /// lane's reset is unknown.
    pub fn known_wait_ms(&self) -> Option<i64> {
        if self.lanes.is_empty() || self.serviceable() {
            return None;
        }
        self.lanes
            .iter()
            .filter_map(|lane| lane.known_wait_ms())
            .filter(|wait| *wait > 0)
            .min()
    }

    pub fn model_cooldown_ms(&self) -> i64 {
        if self.lanes.is_empty()
            || self
                .lanes
                .iter()
                .any(|lane| lane.component_wait("model-cooldown").is_none())
        {
            return 0;
        }
        self.lanes
            .iter()
            .filter_map(|lane| lane.component_wait("model-cooldown"))
            .min()
            .unwrap_or(0)
    }

    pub fn subscription_wait(&self) -> Option<Option<i64>> {
        if self.lanes.is_empty()
            || self.lanes.iter().any(|lane| {
                lane.components
                    .iter()
                    .all(|c| c.reason != "subscription-quota")
            })
        {
            return None;
        }
        if self.lanes.iter().any(|lane| {
            lane.components
                .iter()
                .any(|c| c.reason == "subscription-quota" && c.unknown_reset)
        }) {
            return Some(None);
        }
        Some(
            self.lanes
                .iter()
                .filter_map(|lane| lane.component_wait("subscription-quota"))
                .min(),
        )
    }

    pub fn circuit_gate(&self) -> CandidateCircuitGate {
        if self.lanes.is_empty() {
            return CandidateCircuitGate::NoLane;
        }
        let mut earliest_blocked: Option<i64> = None;
        let mut any_saturated = false;
        for lane in &self.lanes {
            let circuit = lane.component_wait("circuit-cooldown");
            let saturated = lane.component_wait("saturated").is_some();
            if circuit.is_none() && !saturated {
                return CandidateCircuitGate::Serviceable;
            }
            match circuit {
                Some(wait) => {
                    earliest_blocked =
                        Some(earliest_blocked.map_or(wait, |known| known.min(wait)));
                }
                None => any_saturated = true,
            }
        }
        if any_saturated {
            return CandidateCircuitGate::Saturated;
        }
        match earliest_blocked {
            Some(wait) => CandidateCircuitGate::Blocked(wait),
            None => CandidateCircuitGate::Saturated,
        }
    }

    /// Lane ids the draw may pick from in the normal pass:
    /// serviceable, queueable, or warm-probeable lanes only. A
    /// blocked sibling is never substituted by selection.
    pub fn dispatch_lane_ids(&self) -> Vec<String> {
        self.lanes
            .iter()
            .filter(|lane| {
                lane.serviceable()
                    || lane.queueable_only()
                    || self.warm_probeable_lane(lane)
            })
            .map(|lane| lane.lane.lane_id())
            .collect()
    }

    /// Lane ids with no blocking component — the draw prefers
    /// these over queueable siblings instead of queueing beside a
    /// lane that serves now.
    pub fn serviceable_lane_ids(&self) -> Vec<String> {
        self.lanes
            .iter()
            .filter(|lane| lane.serviceable())
            .map(|lane| lane.lane.lane_id())
            .collect()
    }

    /// Lane ids a half-open probe may draw: no hard component.
    /// The probe escapes soft gates on its own candidate's lanes,
    /// never a sibling candidate's claim.
    pub fn probe_lane_ids(&self) -> Vec<String> {
        self.lanes
            .iter()
            .filter(|lane| !lane.hard_blocked())
            .map(|lane| lane.lane.lane_id())
            .collect()
    }

    /// Lane ids a same-candidate combo retry may draw: the retry
    /// bypasses the circuit/model cooldown its own failure just
    /// recorded; every other gate still applies.
    pub fn retry_lane_ids(&self) -> Vec<String> {
        self.lanes
            .iter()
            .filter(|lane| {
                lane.components.iter().all(|c| {
                    c.class == LaneBlockClass::Queueable
                        || matches!(c.reason, "circuit-cooldown" | "model-cooldown")
                })
            })
            .map(|lane| lane.lane.lane_id())
            .collect()
    }

    /// Distinct account identities with a serviceable-or-queueable
    /// lane (affinity pool eligibility; egress duplicates of one
    /// account count once).
    pub fn eligible_account_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        if self.quota_only {
            return keys;
        }
        for lane in &self.lanes {
            if (lane.serviceable() || lane.queueable_only())
                && !keys.contains(&lane.lane.quota_key)
            {
                keys.push(lane.lane.quota_key.clone());
            }
        }
        keys
    }

    /// Account keys of serviceable lanes only — the lanes affinity
    /// may pin to. A blocked pinned account beside a serviceable
    /// sibling must not make the candidate pin-eligible.
    pub fn serviceable_account_keys(&self) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        if self.quota_only {
            return keys;
        }
        for lane in &self.lanes {
            if lane.serviceable() && !keys.contains(&lane.lane.quota_key) {
                keys.push(lane.lane.quota_key.clone());
            }
        }
        keys
    }

    /// Operator skip reason, or `None` when a lane serves now.
    /// Queueable lanes still name their queue: dispatch will wait
    /// for them, health/skip must not call them serviceable.
    pub fn skip_reason(&self) -> Option<String> {
        if self.quota_only {
            return Some(
                "quota-only fallback held until an earlier candidate exhausts quota"
                    .to_string(),
            );
        }
        if self.lanes.is_empty() {
            return self.no_lane_reason.clone();
        }
        if self.lanes.iter().any(|lane| lane.serviceable()) {
            return None;
        }
        // Attribute to the lane dispatch would actually queue on
        // when one is queueable; the earliest hard lane beside it
        // is not why this candidate waits.
        let earliest = self
            .lanes
            .iter()
            .filter(|lane| lane.queueable_only())
            .min_by_key(|lane| lane.freeing_key())
            .or_else(|| self.earliest_lane())
            .expect("lanes non-empty");
        let wait = earliest.wait_ms();
        let base = match earliest.reason() {
            Some("model-banned") => format!("model banned, retry in {wait}ms"),
            Some("subscription-quota") if wait > 0 => {
                format!("subscription quota exhausted, resets in {wait}ms")
            }
            Some("subscription-quota") => "subscription quota exhausted".to_string(),
            Some("quota-exhausted") => format!(
                "quota exhausted on eligible account(s) of {}, retry in {wait}ms",
                self.provider
            ),
            Some("quota-busy") => format!(
                "every eligible account of {} is busy, retry in {wait}ms",
                self.provider
            ),
            Some("quota-cooldown") | Some("pacing") => {
                format!("learned rate-limit gate on every eligible account, retry in {wait}ms")
            }
            Some("model-cooldown") => {
                format!("model cooling on every eligible account, retry in {wait}ms")
            }
            Some("saturated") | Some("free-lane-saturated") => {
                format!(
                    "eligible account(s) of {} at concurrency cap, queueing for a slot",
                    self.provider
                )
            }
            Some("free-lane-budget") => {
                format!("free-lane budget exhausted, retry in {wait}ms")
            }
            Some("free-lane-egress-cooldown") => {
                format!("free-lane egress cooling, retry in {wait}ms")
            }
            Some("free-lane-gate") => {
                format!("free-lane gate parked, retry in {wait}ms")
            }
            Some("free-model-denied") => {
                format!("free model denied on every eligible lane, retry in {wait}ms")
            }
            Some("rate-queue") => {
                format!("provider rate queue full, retry in {wait}ms")
            }
            Some("circuit-cooldown") => {
                format!("circuit cooling on every eligible account, retry in {wait}ms")
            }
            _ => format!("provider unavailable, retry in {wait}ms"),
        };
        // A quota component on any lane is part of the verdict
        // even when a circuit/saturated sibling binds the earliest
        // lane: naming only the sibling masked subscription quota
        // (the reserve unlock already reads quota_verdict()).
        Some(match self.quota_verdict() {
            Some((quota_wait, reason, _))
                if !base.contains("quota") && !base.contains("budget exhausted") =>
            {
                let quota = match reason {
                    "subscription-quota" if quota_wait > 0 => {
                        format!("subscription quota exhausted, resets in {quota_wait}ms")
                    }
                    "subscription-quota" => "subscription quota exhausted".to_string(),
                    "free-lane-budget" => {
                        format!("free-lane budget exhausted, retry in {quota_wait}ms")
                    }
                    _ => format!("quota exhausted, retry in {quota_wait}ms"),
                };
                format!("{base}; {quota}")
            }
            _ => base,
        })
    }
}

/// One lane's live gate verdict. `reason: None` = serviceable now;
/// a reason with `wait_ms: 0` is a block whose reset is unknown
/// (subscription window without a published reset) or which frees
/// on completion (saturation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateLaneWait {
    pub wait_ms: i64,
    pub reason: Option<&'static str>,
    pub scope: Option<&'static str>,
}

/// Judge one candidate's lanes. `reserve` is the request's token
/// reserve at dispatch; surfaces without a request pass `None`
/// and judge a one-token reserve, exactly as before.
pub fn candidate_truth(state: &AppState, candidate: &Candidate) -> CandidateTruth {
    candidate_truth_with_reserve(state, candidate, None)
}

/// [`candidate_truth`] against a roster snapshot the caller took
/// once for a whole listing (combo health / studio): candidates
/// sharing a provider judge lanes from the one pool clone instead
/// of re-cloning it — and re-walking the registry for the config
/// credential — per candidate. Live gates stay fresh per candidate
/// (see [`CandidateTruthSnapshot`]).
pub fn candidate_truth_in(
    state: &AppState,
    candidate: &Candidate,
    snapshot: &CandidateTruthSnapshot,
) -> CandidateTruth {
    candidate_truth_with_reserve_in(state, candidate, None, snapshot)
}

pub fn candidate_truth_with_reserve(
    state: &AppState,
    candidate: &Candidate,
    reserve: Option<crate::router::quota::TokenReserve>,
) -> CandidateTruth {
    candidate_truth_with_reserve_in(state, candidate, reserve, &CandidateTruthSnapshot::new())
}

fn candidate_truth_with_reserve_in(
    state: &AppState,
    candidate: &Candidate,
    reserve: Option<crate::router::quota::TokenReserve>,
    snapshot: &CandidateTruthSnapshot,
) -> CandidateTruth {
    let now_ms = crate::router::quota::now_ms();
    let lanes = candidate_lanes_in(state, candidate, snapshot);
    let no_lane_reason = if lanes.is_empty() {
        Some(candidate_no_lane_reason_in(state, candidate, snapshot))
    } else {
        None
    };
    let reserve = reserve.unwrap_or_else(|| crate::router::quota::TokenReserve::declared(1, 0));
    let queue_wait_ms = state.quota.limits().queue_wait_ms;
    let rate_wait = if state.config.rate_auto_enable_api_key_providers
        && state
            .registry
            .get(&candidate.provider)
            .is_some_and(|entry| !entry.is_local)
    {
        state.rate.queue_wait_ms(&candidate.provider)
    } else {
        0
    };
    let rate_max_wait = state.effective_runtime_limits().rate_max_wait_ms;
    let free_candidate = is_free_lane_candidate(candidate);
    let warm_probe_possible = free_candidate
        && state.config.opencode_free_session_fallback
        && !crate::opencode_free::warm_session_candidates(&candidate.provider).is_empty();
    // Candidate-invariant gate inputs, resolved once instead of per
    // lane: the model ban is one verdict for every lane, the
    // free-lane gate park and budget limits do not vary by lane, and
    // subscription applicability plus its account pool are the
    // candidate's, not each lane's. Per-lane gates below stay fresh.
    let model_ban_remaining_ms = if state
        .circuits
        .is_model_banned(&candidate.provider, &candidate.model)
    {
        Some(
            state
                .circuits
                .model_ban_remaining_ms(&candidate.provider, &candidate.model)
                .max(0),
        )
    } else {
        None
    };
    let free_lane_gate_until = if free_candidate {
        crate::opencode_free::lane_gate_until(now_ms as u128)
    } else {
        None
    };
    let free_budget_limits =
        crate::opencode_free_budget::BudgetLimits::from_config(&state.config);
    let subscription_applies = !lanes.is_empty()
        && candidate.provider == "opencode-go"
        && !is_free_model(state, &candidate.provider, &candidate.model);
    let subscription_accounts = if subscription_applies {
        Some(snapshot.accounts(state, &candidate.provider))
    } else {
        None
    };
    let lane_truths = lanes
        .into_iter()
        .map(|lane| {
            let mut components: Vec<LaneComponent> = Vec::new();
            if rate_wait > 0 {
                components.push(LaneComponent::new(
                    rate_wait.min(i64::MAX as u64) as i64,
                    "rate-queue",
                    "provider",
                    if rate_wait <= rate_max_wait {
                        LaneBlockClass::Queueable
                    } else {
                        LaneBlockClass::Soft
                    },
                    3,
                ));
            }
            let circuit = state.circuits.blocked_remaining_ms(&lane.circuit_key);
            if circuit > 0 {
                components.push(LaneComponent::new(
                    circuit,
                    "circuit-cooldown",
                    "account",
                    LaneBlockClass::Soft,
                    1,
                ));
            } else if state.circuits.is_saturated(&lane.circuit_key) {
                components.push(LaneComponent::new(
                    0,
                    "saturated",
                    "account",
                    LaneBlockClass::Queueable,
                    0,
                ));
            }
            let model_cool = state.circuits.account_model_cooldown_remaining_ms(
                &candidate.provider,
                &candidate.model,
                &lane.circuit_key,
            );
            if model_cool > 0 {
                components.push(LaneComponent::new(
                    model_cool,
                    "model-cooldown",
                    "account-model",
                    LaneBlockClass::Soft,
                    2,
                ));
            }
            if let Some(ban_remaining_ms) = model_ban_remaining_ms {
                components.push(LaneComponent::new(
                    ban_remaining_ms,
                    "model-banned",
                    "model",
                    LaneBlockClass::Hard,
                    6,
                ));
            }
            if let Some(bucket) = &lane.free_bucket {
                // Free-lane gates dispatch actually enforces: the
                // lane gate park, the per-lane learned denial, and
                // the budget bucket. Learned/pacing/quota-tracker
                // gates are not charged or enforced on this lane;
                // judging them here reported blocked lanes dispatch
                // would serve (and vice versa).
                if let Some(until) = free_lane_gate_until {
                    components.push(LaneComponent::new(
                        until
                            .saturating_sub(now_ms as u128)
                            .min(i64::MAX as u128) as i64,
                        "free-lane-gate",
                        "lane",
                        LaneBlockClass::Hard,
                        7,
                    ));
                }
                let decision = crate::opencode_free::decide_for(
                    &candidate.model,
                    &candidate.provider,
                    lane.account_label.as_deref(),
                );
                if !decision.allowed {
                    let mut component = LaneComponent::new(
                        decision
                            .denial
                            .map(|denial| {
                                denial
                                    .until_ms
                                    .saturating_sub(now_ms as u128)
                                    .min(i64::MAX as u128)
                                    as i64
                            })
                            .unwrap_or(0),
                        "free-model-denied",
                        "model",
                        LaneBlockClass::Hard,
                        7,
                    );
                    component.unknown_reset = decision.denial.is_none();
                    components.push(component);
                }
                if let Some((wait, reason)) = crate::opencode_free_budget::bucket_wait(
                    bucket,
                    &free_budget_limits,
                    now_ms as u128,
                )
                {
                    components.push(LaneComponent::new(
                        wait.min(i64::MAX as u128) as i64,
                        reason,
                        "account",
                        if reason == "free-lane-saturated" {
                            LaneBlockClass::Queueable
                        } else {
                            LaneBlockClass::Hard
                        },
                        4,
                    ));
                }
            } else {
                let learned_cool = state.ratelimit.cooldown_remaining_ms(
                    &candidate.provider,
                    &candidate.model,
                    &lane.quota_key,
                    now_ms,
                );
                let limit_set = state
                    .quota
                    .effective_limit_set(&candidate.provider, &lane.quota_key);
                let pacing = state
                    .ratelimit
                    .pacing_block_ms(
                        &candidate.provider,
                        &candidate.model,
                        &lane.quota_key,
                        reserve,
                        |dim| {
                            use crate::router::ratelimit::Dimension::*;
                            let set = limit_set.as_ref()?;
                            match dim {
                                Rps => set.rps,
                                Tps => set.tps,
                                Rpm => set.rpm,
                                Tpm => set.tpm,
                                Rph => set.rph,
                                Tph => set.tph,
                                Rpd => set.rpd,
                                Tpd => set.tpd,
                                Rpw => set.rpw,
                                Tpw => set.tpw,
                                RpMonth => set.rp_month,
                                TpMonth => set.tp_month,
                            }
                            .filter(|limit| *limit > 0)
                        },
                        now_ms,
                    )
                    .unwrap_or(0);
                let learned_wait = learned_cool.max(pacing);
                if learned_wait > 0 {
                    components.push(LaneComponent::new(
                        learned_wait.min(i64::MAX as u64) as i64,
                        if learned_cool >= pacing {
                            "quota-cooldown"
                        } else {
                            "pacing"
                        },
                        "account-model",
                        if learned_wait <= queue_wait_ms {
                            LaneBlockClass::Queueable
                        } else {
                            LaneBlockClass::Hard
                        },
                        3,
                    ));
                }
                match state.quota.check_with_reserve(
                    &candidate.provider,
                    &lane.quota_key,
                    now_ms,
                    reserve,
                ) {
                    crate::router::quota::Verdict::Allowed => {}
                    crate::router::quota::Verdict::Exhausted {
                        retry_after_ms,
                        limit,
                    } => {
                        let mut component = LaneComponent::new(
                            retry_after_ms.min(i64::MAX as u64) as i64,
                            "quota-exhausted",
                            "account",
                            LaneBlockClass::Hard,
                            4,
                        );
                        component.limit = Some(limit);
                        components.push(component);
                    }
                    crate::router::quota::Verdict::Busy { retry_after_ms } => {
                        components.push(LaneComponent::new(
                            retry_after_ms.min(i64::MAX as u64) as i64,
                            "quota-busy",
                            "account",
                            LaneBlockClass::Queueable,
                            4,
                        ))
                    }
                }
                if let Some(reset_wait) = subscription_accounts.as_deref().and_then(|accounts| {
                    subscription_lane_wait_in(candidate, &lane, accounts)
                }) {
                    let mut component = LaneComponent::new(
                        reset_wait.unwrap_or(0),
                        "subscription-quota",
                        "account",
                        if reset_wait.is_some() {
                            LaneBlockClass::Hard
                        } else {
                            LaneBlockClass::Soft
                        },
                        5,
                    );
                    component.unknown_reset = reset_wait.is_none();
                    components.push(component);
                }
            }
            LaneTruth { lane, components }
        })
        .collect();
    CandidateTruth {
        id: candidate.identity(),
        provider: candidate.provider.clone(),
        model: candidate.model.clone(),
        quota_only: candidate.quota_only,
        lanes: lane_truths,
        no_lane_reason,
        warm_probe_possible,
    }
}

/// Per-lane wait view of one lane of the candidate's truth.
pub fn candidate_lane_wait(
    state: &AppState,
    candidate: &Candidate,
    lane: &CandidateLane,
    _now_ms: u64,
) -> CandidateLaneWait {
    candidate_truth(state, candidate)
        .lanes
        .iter()
        .find(|truth| &truth.lane == lane)
        .map(|truth| truth.lane_wait())
        .unwrap_or(CandidateLaneWait {
            wait_ms: 0,
            reason: Some("no-lane"),
            scope: Some("account"),
        })
}

/// Earliest wait until some allowed lane can serve; 0 when one can
/// serve now (or when the block's reset is unknown / no lane exists —
/// callers that must distinguish use [`candidate_skip_reason`]).
pub fn candidate_wait_ms(state: &AppState, candidate: &Candidate) -> i64 {
    candidate_truth(state, candidate).wait_ms()
}

/// Known wait until some allowed lane can serve, for Retry-After.
pub fn candidate_known_wait_ms(state: &AppState, candidate: &Candidate) -> Option<i64> {
    candidate_truth(state, candidate).known_wait_ms()
}

/// Model-cooldown wait that actually gates this candidate.
pub fn candidate_model_cooldown_ms(state: &AppState, candidate: &Candidate) -> i64 {
    candidate_truth(state, candidate).model_cooldown_ms()
}

/// Circuit/concurrency gate judged on allowed lanes only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateCircuitGate {
    Serviceable,
    /// Every allowed lane is at its concurrency cap, none cooling:
    /// queue for a slot instead of soft-skipping into the prober.
    Saturated,
    /// Every allowed lane is cooling/breaker-open (or saturated
    /// beside cooling lanes); earliest blocked reset in ms.
    Blocked(i64),
    NoLane,
}

pub fn candidate_circuit_gate(
    state: &AppState,
    candidate: &Candidate,
) -> CandidateCircuitGate {
    candidate_truth(state, candidate).circuit_gate()
}

/// (tier, reset_in_ms, remaining, spendable, account_keys) for one
/// candidate judged only on lanes that may serve it. Spendable is
/// lane truth (a serviceable lane exists); account_keys are the
/// serviceable lanes' keys, the only lanes affinity may pin to.
fn candidate_quota(
    state: &AppState,
    candidate: &Candidate,
    now_ms: u64,
) -> (u8, u64, u64, bool, Vec<String>) {
    let truth = candidate_truth(state, candidate);
    if truth.lanes.is_empty() {
        return (4, u64::MAX, 0, false, Vec::new());
    }
    let account_keys = truth.serviceable_account_keys();
    let mut best: Option<(u8, u64, u64)> = None;
    for lane in &truth.lanes {
        let key = if lane.serviceable() && !candidate.quota_only {
            let quota_truth = state.ratelimit.account_model_quota_truth(
                &candidate.provider,
                &candidate.model,
                &lane.lane.quota_key,
                now_ms,
            );
            quota_tier(quota_truth, now_ms)
        } else {
            let reset = if lane.wait_ms() > 0 {
                lane.wait_ms() as u64
            } else if matches!(
                lane.reason(),
                Some("saturated") | Some("free-lane-saturated")
            ) {
                0
            } else {
                u64::MAX
            };
            (3, reset, 0)
        };
        if best.is_none_or(|known| key < known) {
            best = Some(key);
        }
    }
    let (tier, reset_in, remaining) = best.unwrap_or((1, u64::MAX, 0));
    (tier, reset_in, remaining, truth.serviceable(), account_keys)
}

/// Affinity serve-credit eligibility, judged on lane truth — never
/// raw lane/candidate counts, which credited cap windows for pools
/// where only one lane could serve (cooling siblings, duplicate
/// egress lanes, dead candidates). Pool half: at least two
/// distinct serviceable-or-queueable account identities.
pub fn affinity_pool_eligible(state: &AppState, candidate: &Candidate) -> bool {
    candidate_truth(state, candidate)
        .eligible_account_keys()
        .len()
        >= 2
}

/// Combo half of [`affinity_pool_eligible`]: at least two distinct
/// candidates with a serviceable-or-queueable lane. Exact
/// duplicates count once. Computed once per request by dispatch.
pub fn affinity_combo_eligible(state: &AppState, candidates: &[Candidate]) -> bool {
    let mut ids: Vec<String> = Vec::new();
    for candidate in candidates {
        let truth = candidate_truth(state, candidate);
        if !truth.eligible_account_keys().is_empty() && !ids.contains(&truth.id) {
            ids.push(truth.id);
        }
    }
    ids.len() >= 2
}

fn group_load(state: &AppState, group: &StepGroup) -> i64 {
    // Load of the lane dispatch would actually pick: least-loaded
    // allowed account per candidate, plus ordering reservations.
    // Provider/model load alone herded same-provider models and
    // credited a pinned candidate with its siblings' idleness.
    let mut seen: Vec<(&str, &str, Option<&str>)> = Vec::new();
    let mut load = 0i64;
    for c in &group.candidates {
        let marker = (
            c.provider.as_str(),
            c.model.as_str(),
            c.pinned_connection_id.as_deref(),
        );
        if seen.contains(&marker) {
            continue;
        }
        seen.push(marker);
        let lanes = candidate_lanes(state, c);
        let account_load = if lanes.is_empty() {
            i64::MAX / 4
        } else {
            lanes
                .iter()
                .map(|lane| state.circuits.inflight(&lane.circuit_key))
                .min()
                .unwrap_or(0)
        };
        // Model in-flight distinguishes same-provider models sharing
        // one account (or none): account load alone ties them and
        // least-used degenerates to declared order.
        let model_load = state
            .circuits
            .inflight_for_model(&c.provider, &c.model)
            .saturating_sub(state.circuits.reserved_for_model(&c.provider, &c.model));
        load = load.saturating_add(
            account_load
                .saturating_add(model_load)
                .saturating_add(state.circuits.reserved_for_model(&c.provider, &c.model)),
        );
    }
    load
}

fn group_last_used_ms(state: &AppState, group: &StepGroup) -> u64 {
    // Per account+model last success: provider-level last success is
    // shared by every model of the provider, so least-used degenerated
    // to priority for same-provider candidates.
    let mut latest = 0u64;
    for c in &group.candidates {
        for lane in candidate_lanes(state, c) {
            latest = latest.max(state.ratelimit.last_used_ms(
                &c.provider,
                &c.model,
                &lane.quota_key,
            ));
        }
    }
    latest
}

fn group_context_window(state: &AppState, group: &StepGroup) -> i64 {
    group
        .candidates
        .iter()
        .map(|c| {
            state
                .capabilities_for_model(&c.provider, &c.model)
                .context_window
        })
        .max()
        .unwrap_or(0)
}

fn group_cost(group: &StepGroup) -> u64 {
    // Known price in milli-$/1M (ceil, so sub-$0.001 never truncates
    // to free; a stated $0 stays 0). A compatible relay with no price
    // of its own orders by the median priced row for the same model
    // (ordering estimate only, never billing); truly unknown sorts
    // after every known price. Sorting only by exact-provider price
    // made cost-optimized degenerate to priority on priced relays.
    group
        .candidates
        .iter()
        .map(|c| {
            let price = model_cost(&c.provider, &c.model)
                .and_then(|cost| cost.blended_per_1m())
                .or_else(|| crate::model_catalog::ordering_blended_estimate(&c.provider, &c.model));
            match price {
                Some(price) if price > 0.0 => ((price * 1000.0).ceil() as u64).max(1),
                Some(_) => 0,
                None => 1_000_000_000 + provider_cost(&c.provider) * 1000,
            }
        })
        .min()
        .unwrap_or(u64::MAX)
}

/// Deterministic 1-in-8 exploration for the load-based strategies:
/// when the runner-up carries no more load than the head, it leads
/// periodically so a candidate exiled by one slow/failed first sample
/// (stale last-success, EWMA at account level) earns a fresh verdict
/// instead of losing every deterministic draw. Never sends load to a
/// busier candidate, and display reads stay pure.
#[derive(Clone)]
pub struct OrderAffinity {
    pub key: crate::router::selection::AffinityKey,
    pub est_prefix_tokens: u64,
}

pub fn quota_tier(
    truth: Option<crate::router::ratelimit::QuotaTruth>,
    now_ms: u64,
) -> (u8, u64, u64) {
    let Some(truth) = truth else {
        return (1, u64::MAX, 0);
    };
    let reset_in = truth
        .reset_at_ms
        .map(|reset| reset.saturating_sub(now_ms))
        .unwrap_or(u64::MAX);
    if truth.cooling_ms > 0 || truth.remaining == 0 {
        return (3, reset_in, 0);
    }
    if truth.fraction > 0.05 || reset_in <= 10_000 {
        (0, reset_in, truth.remaining)
    } else {
        (2, reset_in, truth.remaining)
    }
}

fn group_quota_tier(state: &AppState, group: &StepGroup, now_ms: u64) -> (u8, u64, u64) {
    group
        .candidates
        .iter()
        .map(|candidate| {
            let (tier, reset_in, remaining, _, _) = candidate_quota(state, candidate, now_ms);
            (tier, reset_in, remaining)
        })
        .min()
        .unwrap_or((4, u64::MAX, 0))
}

fn group_spendable(state: &AppState, group: &StepGroup, now_ms: u64) -> bool {
    group
        .candidates
        .iter()
        .any(|candidate| candidate_quota(state, candidate, now_ms).3)
}

fn group_latency_ms(state: &AppState, group: &StepGroup, now_ms: u64) -> i64 {
    // Model+account EWMA only: a fast sibling model/account must not
    // lend its latency to a dead pin or a slow model. No sample yet
    // is the neutral prior, not a sibling's verdict. Lanes, not raw
    // accounts: an undesignated free-lane sibling lends nothing.
    let mut best: Option<f64> = None;
    let mut any_lane = false;
    for candidate in &group.candidates {
        for lane in candidate_lanes(state, candidate) {
            any_lane = true;
            if let Some(latency) = state.selection.ewma_latency_for_model_ms(
                &candidate.provider,
                &candidate.model,
                &lane.quota_key,
                now_ms,
            ) {
                best = Some(best.map_or(latency, |known: f64| known.min(latency)));
            }
        }
    }
    if !any_lane {
        return i64::MAX / 4;
    }
    best.map(|latency| latency.round() as i64).unwrap_or(500)
}

fn explore_equal_load(state: &AppState, sub: &mut [StepGroup], cursor_key: &str) {
    explore_equal_load_spendable(state, sub, cursor_key, true);
}

fn explore_equal_load_spendable(
    state: &AppState,
    sub: &mut [StepGroup],
    cursor_key: &str,
    spendable_only: bool,
) {
    if preview_only() || sub.len() < 2 {
        return;
    }
    if next_rr_offset(&format!("explore:{cursor_key}"), 8) != 7 {
        return;
    }
    // Rotate the explore target over every non-head candidate: swapping
    // only the runner-up exiled candidate C forever (the winner became
    // most-recent head, the runner-up swapped in 1-in-8, C never led).
    let target = 1 + next_rr_offset(
        &format!("explore-target:{cursor_key}"),
        (sub.len() - 1) as u64,
    ) as usize;
    let now = crate::router::quota::now_ms();
    // The spendable gate is relative, not absolute: never explore from
    // a spendable head onto a strictly worse quota tier, but when the
    // head is itself unspendable (quota tier >= the target's — e.g.
    // every candidate tier 4 with no dispatch lane) exploration must
    // still rotate on ordering, or the head wins forever and the
    // 1-in-8 counter advances into a veto every time. This is load
    // accounting on selection only; affinity pin/cap credit stays
    // serve-only in selection.rs and is not touched here.
    let target_may_lead = !spendable_only
        || group_spendable(state, &sub[target], now)
        || group_quota_tier(state, &sub[target], now)
            <= group_quota_tier(state, &sub[0], now);
    if group_load(state, &sub[target]) <= group_load(state, &sub[0]) && target_may_lead {
        sub.swap(0, target);
    }
}

/// Order step blocks according to the strategy.
///
/// Blocks whose members came from the scored free roster carry `order_locked`:
/// that step's order *is* the ranking, so the strategy is applied to the
/// remaining blocks only, and those are written back into their own declared
/// slots. Locking the whole combo instead would silently turn `round-robin`
/// into `priority` for any combo that merely *contains* an `auto/best-free`
/// step — which is exactly what made `coding-free` always start at candidate
/// #1.
fn order_groups_with_features(
    state: &AppState,
    strategy: &str,
    groups: Vec<StepGroup>,
    features: Option<&RequestFeatures>,
    cursor_key: &str,
) -> Vec<StepGroup> {
    order_groups_with_affinity(state, strategy, groups, features, cursor_key, "", None)
}

/// Stable partition by lane-truth rank after the strategy has
/// ordered within each rank: a blocked lane never leads a lane
/// that can serve, whatever the strategy (priority, round-robin,
/// weighted, cost, decision…) scored it. Nested blocks stay whole;
/// a block ranks by its best candidate.
fn partition_groups_by_truth(state: &AppState, groups: &mut [StepGroup]) {
    let mut ranks: std::collections::HashMap<String, u8> = std::collections::HashMap::new();
    let mut rank_of = |candidate: &Candidate| -> u8 {
        let id = candidate.identity();
        if let Some(rank) = ranks.get(&id) {
            return *rank;
        }
        let rank = candidate_truth(state, candidate).order_rank();
        ranks.insert(id, rank);
        rank
    };
    // Within a nested block too: its blocked members tail its
    // serviceable ones, strategy order preserved inside a rank.
    for group in groups.iter_mut() {
        let mut indexed: Vec<(u8, usize, Candidate)> = group
            .candidates
            .iter()
            .cloned()
            .enumerate()
            .map(|(index, candidate)| (rank_of(&candidate), index, candidate))
            .collect();
        // Promotion is judged against strategy order: a candidate
        // that overtakes a worse-ranked predecessor serves as
        // fallback, not first choice.
        let original_ranks: Vec<u8> = indexed.iter().map(|(rank, _, _)| *rank).collect();
        for (rank, index, candidate) in indexed.iter_mut() {
            if original_ranks[..*index].iter().any(|earlier| earlier > rank) {
                candidate.promoted_over_blocked = true;
            }
        }
        indexed.sort_by_key(|(rank, index, _)| (*rank, *index));
        group.candidates = indexed.into_iter().map(|(_, _, c)| c).collect();
    }
    let group_ranks: Vec<u8> = groups
        .iter()
        .map(|group| {
            group
                .candidates
                .iter()
                .map(&mut rank_of)
                .min()
                .unwrap_or(3)
        })
        .collect();
    let mut indexed: Vec<(u8, usize, StepGroup)> = groups
        .iter()
        .cloned()
        .enumerate()
        .map(|(index, mut group)| {
            if group_ranks[..index]
                .iter()
                .any(|earlier| *earlier > group_ranks[index])
            {
                for candidate in group.candidates.iter_mut() {
                    candidate.promoted_over_blocked = true;
                }
            }
            (group_ranks[index], index, group)
        })
        .collect();
    indexed.sort_by_key(|(rank, index, _)| (*rank, *index));
    for (slot, (_, _, group)) in indexed.into_iter().enumerate() {
        groups[slot] = group;
    }
}

/// For the share-based strategies, a zero/negative/non-finite weight
/// is no share: while any member declares a finite positive share,
/// no-share members are last-resort failover, never head and never
/// ahead of a positive member on failover. Slot/draw logic alone
/// cannot promise that: `rotate_left` leaves a no-share member
/// mid-chain, and `order_locked` roster blocks (or a lone unlocked
/// member beside them) bypass slots entirely, so a zero-weight
/// `auto/free` step could head the chain forever. Stable, so
/// positive order and roster ranking inside each class survive.
/// With no positive member there is no declared share anywhere and
/// the equal-rotation/uniform fallbacks keep the declared order.
/// Runs before the truth partition: a blocked positive still
/// demotes below a serviceable no-share member.
fn partition_no_share_tail(strategy: &str, groups: &mut [StepGroup]) {
    if !matches!(normalize_strategy(strategy), "round-robin" | "weighted") {
        return;
    }
    let has_share = |group: &StepGroup| group.weight.is_finite() && group.weight > 0.0;
    if groups.iter().any(has_share) && groups.iter().any(|group| !has_share(group)) {
        groups.sort_by_key(|group| !has_share(group));
    }
}

fn order_groups_with_affinity(
    state: &AppState,
    strategy: &str,
    mut groups: Vec<StepGroup>,
    features: Option<&RequestFeatures>,
    cursor_key: &str,
    combo_name: &str,
    affinity: Option<&OrderAffinity>,
) -> Vec<StepGroup> {
    let slots: Vec<usize> = groups
        .iter()
        .enumerate()
        .filter(|(_, g)| !g.order_locked)
        .map(|(i, _)| i)
        .collect();
    // A single unlocked nested block is still pinnable: its
    // candidates are the chain, and the affinity pin must be
    // able to head it even with no sibling group to outrank.
    let single_pinnable = slots.len() == 1
        && groups[slots[0]].candidates.len() > 1
        && affinity.is_some()
        && !preview_only()
        && normalize_strategy(strategy) == "smart";
    if groups.len() <= 1 && !single_pinnable {
        return groups;
    }
    if slots.len() <= 1 && !single_pinnable {
        partition_no_share_tail(strategy, &mut groups);
        partition_groups_by_truth(state, &mut groups);
        return groups;
    }
    let mut sub: Vec<StepGroup> = slots.iter().map(|&i| groups[i].clone()).collect();
    match normalize_strategy(strategy) {
        "round-robin" => {
            if !preview_only() {
                // Normalize by the smallest positive weight: stored
                // 1e308 weights summed to inf and the last candidate
                // took 100% of draws, while scaling the largest to
                // 100 slots froze equal weights at head for 100 calls.
                // Smallest-positive = 1 slot keeps the ratio and the
                // rotation period short (equal weights: 1 slot each).
                let min_weight = sub
                    .iter()
                    .map(|group| group.weight)
                    .filter(|weight| weight.is_finite() && *weight > 0.0)
                    .fold(f64::INFINITY, f64::min);
                let slots: Vec<u64> = sub
                    .iter()
                    .map(|group| {
                        if !min_weight.is_finite() {
                            // No positive weight declared: equal rotation,
                            // mirroring the weighted all-zero fallback.
                            1
                        } else if group.weight.is_finite() && group.weight > 0.0 {
                            ((group.weight / min_weight).round() as u64).clamp(1, 100)
                        } else {
                            // Zero/negative/non-finite weight is no share,
                            // as in `weighted`: it must not lead the chain
                            // while a positive member exists. It stays in
                            // the chain as failover tail.
                            0
                        }
                    })
                    .collect();
                let total: u64 = slots.iter().sum();
                let mut slot = next_rr_offset(cursor_key, total);
                let mut head = 0usize;
                for (index, count) in slots.iter().enumerate() {
                    if slot < *count {
                        head = index;
                        break;
                    }
                    slot -= *count;
                }
                sub.rotate_left(head);
            }
        }
        "random" => {
            use rand::seq::SliceRandom;
            if !preview_only() {
                sub.shuffle(&mut rand::rng());
            }
        }
        "p2c" => {
            // power-of-two-choices over the least-loaded pair
            //
            // Sampled and swapped only for a real dispatch: a display read
            // keeps the declared order (it shows the chain, not a random head)
            // and leaves load state untouched.
            if !preview_only() {
                let len = sub.len();
                let mut rng = rand::rng();
                let a = rand::Rng::random_range(&mut rng, 0..len);
                // Sample without replacement: with replacement the pair
                // often collapsed to one choice and the last candidate
                // could never be the second choice.
                let b = if len > 1 {
                    (a + 1 + rand::Rng::random_range(&mut rng, 0..len - 1)) % len
                } else {
                    a
                };
                let load = |g: &StepGroup| group_load(state, g);
                // The lighter of the two choices must end up at the *front* of the
                // chain, not merely swapped between two sampled slots — otherwise
                // the busiest candidate keeps its declared position and the
                // load-balancing never reaches the dispatch order.
                // Tiebreak least-recently-successful: most-recent-wins herded
                // (winner refreshed, loser never did and stayed exiled).
                let now = crate::router::quota::now_ms();
                let score = |g: &StepGroup| {
                    (
                        load(g),
                        group_last_used_ms(state, g),
                        group_latency_ms(state, g, now),
                    )
                };
                let lighter = if a != b && score(&sub[a]) > score(&sub[b]) {
                    b
                } else {
                    a
                };
                sub.swap(0, lighter);
            }
        }
        "weighted" => {
            // Select one candidate and keep the rest in their declared order.
            //
            // The old form used `drain(..i)` to drop everything before the
            // pick, which shortened `sub` while the rewrite loop below still
            // indexed it with the original slot count — with three or more
            // candidates the rewrite panicked on the out-of-range index, and
            // the request died with a closed connection.
            // The weighted draw is a roll of the dice for a real request; a
            // display read keeps the declared order instead of rolling
            // (`selected = 0` makes the rotation below a no-op).
            let selected = if preview_only() {
                0usize
            } else {
                let weight_of = |g: &StepGroup| {
                    if g.weight.is_finite() && g.weight > 0.0 {
                        g.weight
                    } else {
                        0.0
                    }
                };
                let max_weight = sub.iter().map(weight_of).fold(0.0f64, f64::max);
                let normalized = |g: &StepGroup| {
                    if max_weight > 0.0 {
                        weight_of(g) / max_weight
                    } else {
                        0.0
                    }
                };
                let total: f64 = sub.iter().map(normalized).sum();
                if total <= 0.0 || !total.is_finite() {
                    rand::Rng::random_range(&mut rand::rng(), 0..sub.len())
                } else {
                    let mut pick = rand::Rng::random::<f64>(&mut rand::rng()) * total;
                    let mut chosen = sub.len() - 1;
                    for (i, g) in sub.iter().enumerate() {
                        pick -= normalized(g);
                        if pick < 0.0 {
                            chosen = i;
                            break;
                        }
                    }
                    chosen
                }
            };
            // Picked first; the rest keep declared order as failover.
            // (Re-draw on failure would need dispatch feedback; the
            // declared tail is the documented fallback.)
            sub.rotate_left(selected);
        }
        "least-used" => {
            // Lightest first; sequential traffic ties at zero load,
            // so least-recently-successful breaks the tie (otherwise
            // least-used degenerates to priority between requests).
            let now = crate::router::quota::now_ms();
            sub.sort_by_key(|g| {
                (
                    group_load(state, g),
                    group_last_used_ms(state, g),
                    group_latency_ms(state, g, now),
                )
            });
            explore_equal_load(state, &mut sub, cursor_key);
        }
        "lkgp" => {
            // Most-recent success first. `Reverse(elapsed)` put the provider
            // that had *not* succeeded for the longest time at the head, which
            // is exactly the opposite of last-known-good preference; a
            // provider that has never succeeded sorts last.
            // Decay: a success older than 10 minutes is stale
            // evidence; stale groups sort by load among themselves.
            let now = crate::router::quota::now_ms();
            sub.sort_by_key(|g| {
                let last_used = group_last_used_ms(state, g);
                let stale = last_used == 0 || now.saturating_sub(last_used) > 600_000;
                (
                    stale,
                    std::cmp::Reverse(last_used),
                    group_latency_ms(state, g, now),
                    group_load(state, g),
                )
            });
            explore_equal_load(state, &mut sub, cursor_key);
        }
        "cost-optimized" => {
            let now = crate::router::quota::now_ms();
            sub.sort_by_key(|g| {
                (
                    group_cost(g),
                    group_load(state, g),
                    group_last_used_ms(state, g),
                    group_latency_ms(state, g, now),
                )
            });
        }
        "context-optimized" => {
            // Largest context window first (the candidate most likely to hold
            // a long conversation without a fit failure), lightest as the
            // tiebreak. Capability overrides feed this via
            // `capabilities_for_model`, so an operator-corrected window
            // changes the order too.
            sub.sort_by_key(|g| {
                (
                    std::cmp::Reverse(group_context_window(state, g)),
                    group_load(state, g),
                )
            });
        }
        "decision"
            if features.is_some_and(|f| {
                f.has_signal()
                    // With Artificial Analysis quality data opted in and
                    // loaded, a plain request still has something to
                    // decide on: general intelligence + cost. Without it,
                    // no-signal traffic keeps failing open to `smart`.
                    || (state.config.aa_api_key.is_some() && crate::aa_quality::is_active())
            }) =>
        {
            // Deterministic content-aware scoring (see RequestFeatures):
            // eligible candidates first, then score, declared order as the
            // stable tiebreak. A nested block is judged by its best member
            // and never split. Each candidate is stamped with its own
            // reason for the request log/history.
            let features = features.expect("checked by the match guard");
            let mut scored: Vec<(bool, i64, StepGroup)> = sub
                .into_iter()
                .map(|mut group| {
                    let mut best: Option<(bool, i64)> = None;
                    for candidate in &mut group.candidates {
                        let verdict = decision_score(features, &decision_profile(state, candidate));
                        candidate.decision_reason =
                            Some(format!("decision:{}", verdict.reasons.join("+")));
                        let key = (verdict.eligible, verdict.score);
                        if best.is_none_or(|b| key > b) {
                            best = Some(key);
                        }
                    }
                    let (eligible, score) = best.unwrap_or((true, 0));
                    (eligible, score, group)
                })
                .collect();
            // Stable sort: equal verdicts keep declared (priority) order.
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
            sub = scored.into_iter().map(|(_, _, group)| group).collect();
        }
        // `decision` collapsed to `smart` (legacy migration in
        // normalize_strategy), so this arm is the whole smart family.
        "smart" => {
            let now = crate::router::quota::now_ms();
            sub.sort_by_key(|g| {
                let last_used = group_last_used_ms(state, g);
                let stale = last_used == 0 || now.saturating_sub(last_used) > 600_000;
                let (tier, reset_in, remaining) = group_quota_tier(state, g, now);
                (
                    group_load(state, g),
                    tier,
                    reset_in,
                    remaining,
                    group_latency_ms(state, g, now),
                    group_cost(g),
                    stale,
                    last_used,
                )
            });
            let mut pinned = false;
            if let Some(affinity) = affinity.filter(|_| !preview_only()) {
                // Every candidate in every group (nested members are
                // not just the group's head), judged spendable on its
                // allowed accounts only.
                let mut flat: Vec<((usize, usize), crate::router::selection::ComboAffinityCandidate)> =
                    Vec::new();
                for (group_index, group) in sub.iter().enumerate() {
                    for (candidate_index, candidate) in group.candidates.iter().enumerate() {
                        let (_, _, _, spendable, account_keys) =
                            candidate_quota(state, candidate, now);
                        flat.push((
                            (group_index, candidate_index),
                            crate::router::selection::ComboAffinityCandidate {
                                candidate_id: candidate.identity(),
                                provider: candidate.provider.clone(),
                                model: candidate.model.clone(),
                                spendable,
                                account_keys,
                            },
                        ));
                    }
                }
                let affinity_candidates: Vec<_> =
                    flat.iter().map(|(_, candidate)| candidate).cloned().collect();
                let config = state
                    .selection_config
                    .read()
                    .map(|guard| (*guard).clone())
                    .unwrap_or_default();
                if let Some(flat_index) = state.selection.combo_pin_index(
                    &config,
                    combo_name,
                    &affinity.key,
                    affinity.est_prefix_tokens,
                    &affinity_candidates,
                    now,
                ) {
                    let (index, candidate_index) = flat[flat_index].0;
                    // The pin names a candidate, not its enclosing
                    // block: moving only the nested group to the
                    // front left a sibling at the head dispatching
                    // first, so the pin never served.
                    if candidate_index != 0 {
                        let candidate = sub[index].candidates.remove(candidate_index);
                        sub[index].candidates.insert(0, candidate);
                    }
                    if index != 0 {
                        let group = sub.remove(index);
                        sub.insert(0, group);
                    }
                    pinned = true;
                }
            }
            if !pinned {
                explore_equal_load(state, &mut sub, cursor_key);
            }
        }
        // priority (incl. legacy fill-first/auto) → declared order
        _ => {}
    }
    for (slot, idx) in slots.iter().enumerate() {
        groups[*idx] = sub[slot].clone();
    }
    partition_no_share_tail(strategy, &mut groups);
    partition_groups_by_truth(state, &mut groups);
    groups
}

/// Order candidates according to the strategy.
pub fn order_candidates(state: &AppState, strategy: &str, cands: Vec<Candidate>) -> Vec<Candidate> {
    order_candidates_with_features(state, strategy, cands, None)
}

/// [`order_candidates`] with the request's content signals, for the
/// `decision` strategy. Other strategies ignore `features`.
pub fn order_candidates_with_features(
    state: &AppState,
    strategy: &str,
    cands: Vec<Candidate>,
    features: Option<&RequestFeatures>,
) -> Vec<Candidate> {
    let groups: Vec<StepGroup> = cands
        .into_iter()
        .map(|c| StepGroup {
            weight: c.weight,
            order_locked: c.order_locked,
            candidates: vec![c],
        })
        .collect();
    let cursor_key = groups
        .iter()
        .flat_map(|g| g.candidates.iter())
        .map(|c| format!("{}/{}", c.provider, c.model))
        .collect::<Vec<_>>()
        .join(",");
    let ordered: Vec<Candidate> =
        order_groups_with_features(state, strategy, groups, features, &cursor_key)
            .into_iter()
            .flat_map(|group| group.candidates)
            .collect();
    ordered
}

/// Parse "provider" | "provider/model" | "provider=model" | "provider/model=2".
pub fn parse_provider_spec(spec: &str) -> (String, Option<String>, f64) {
    let (head, weight) = match spec.rsplit_once('=') {
        Some((h, w)) if !h.is_empty() => (
            h,
            w.parse::<f64>()
                .ok()
                .filter(|weight| weight.is_finite() && *weight >= 0.0)
                .map(|weight| weight.min(100.0))
                .unwrap_or(1.0),
        ),
        _ => (spec, 1.0),
    };
    match head.split_once('/') {
        Some((p, m)) => (p.to_string(), Some(m.to_string()), weight),
        None => (head.to_string(), None, weight),
    }
}

#[allow(clippy::too_many_arguments)]
fn candidates_for_combo(
    state: &AppState,
    combo_name: &str,
    strategy: Option<&str>,
    providers: &[String],
    models: &[String],
    targets: &[ComboTarget],
    model_str: &str,
    parsed: &crate::model::ParsedModel,
    features: Option<&RequestFeatures>,
    affinity: Option<&OrderAffinity>,
    ctx: &mut ExpansionCtx,
) -> Option<Vec<Candidate>> {
    let requested_name = model_str.strip_prefix("combo/").unwrap_or(model_str);
    let parsed_name = parsed.model.clone();
    // A combo matches when the request *names* it, or names a model the combo
    // declares — either in `models` or in a provider spec (`alpha/m` declares
    // `m` for this combo, which is how the config-only combos below work).
    //
    // An empty `models` list used to be a catch-all: any request reaching a
    // config combo with no model list was swallowed by it, so an unrelated
    // `model=x` was answered by a combo that had nothing to do with the
    // request and the real model was never tried.
    let spec_models: Vec<String> = providers
        .iter()
        .filter_map(|spec| parse_provider_spec(spec).1)
        .collect();
    let declared = models
        .iter()
        .chain(spec_models.iter())
        .any(|m| m == model_str || m == &parsed_name || m == requested_name);
    // A combo claims a model when the request names the combo itself or a
    // model the combo declares. An empty `models` list is not a claim — that
    // was the catch-all that let a config combo swallow requests that named a
    // completely different model — but a *provider spec* that carries a model
    // is a claim, which is how `alpha/m` combos keep working.
    //
    // Explicit provider means explicit: an `openai/gpt-4o` style request
    // names a provider, and only that provider may serve it. A combo that
    // merely declares the model id must never claim it — not via a step on
    // a different provider, and not via an `openai-compatible-*` /
    // `anthropic-compatible-*` step either (that used to let any combo
    // containing a compatible step hijack the request, so the named
    // provider was never tried). The caller who wants the combo names the
    // combo. A bare model whose provider is only inferred by the alias
    // table (`claude-sonnet-4-5` → anthropic, `is_alias`) is not an
    // explicit provider request: a combo declaring that model may still
    // claim it, which is how model-named combos work.
    let explicit_provider = parsed.provider.is_some() && !parsed.is_alias;
    let combo_can_serve = declared || requested_name == combo_name;
    // A combo that *is* the requested name needs no lane evidence: naming it is
    // the whole grant. Without this, a combo whose members sit on other
    // providers could not field the request that names it, and the fallback
    // order would hand the request to whichever combo declares a member with
    // the same model id. Only the name the caller typed counts — the parsed
    // model is not evidence, or a `provider/model` request could be hijacked by
    // an unrelated combo named `model`.
    let named = requested_name == combo_name;
    let matches_model = named || (combo_can_serve && !explicit_provider);
    if !matches_model || providers.is_empty() {
        return None;
    }
    // A step may name a provider, a `provider/model`, another combo, or an
    // `auto/*` virtual combo: the last two expand here so an operator can build
    // `coding-free → auto/free` without copying the free roster by hand.
    let member_model = if parsed.provider.is_some() {
        parsed.model.clone()
    } else {
        model_str.to_string()
    };
    let mut chain = vec![combo_name.to_string()];
    let (groups, expansion_truncated) = expand_groups_in(
        state,
        providers,
        targets,
        &member_model,
        0,
        &mut chain,
        combo_name,
        features,
        affinity,
        ctx,
    );
    // Hidden models are excluded from combo dispatch as well as catalog
    // discovery. Otherwise a failed visible target can fall through to a
    // model the operator explicitly disabled in the dashboard. Filtering
    // happens before ordering, so a hidden member cannot hold a rotation slot.
    let mut groups = dedupe_groups(visible_groups(state, groups));
    if !named {
        // Bare-model claim, not a named combo: the combo may only serve
        // the model the caller actually asked for. Expanding the whole
        // chain let any combo declaring model X answer a bare `X`
        // request with a sibling model chosen by its strategy — silent
        // wrong-model serving, with the allow-list checked against X.
        // Naming the combo (`combo/<name>`) keeps the full chain.
        for group in &mut groups {
            group
                .candidates
                .retain(|c| c.model == member_model || c.model == parsed_name);
        }
        groups.retain(|g| !g.candidates.is_empty());
    }
    if groups.is_empty() {
        return None;
    }
    // Truncation (visit budget, candidate cap, depth) may have
    // stamped a candidate that the visible/bare-model filtering or
    // dedupe above then dropped; the context-level expansion flag
    // re-stamps the first survivor so truncation is never silent
    // while any candidate remains.
    if expansion_truncated
        || groups
            .iter()
            .flat_map(|g| g.candidates.iter())
            .any(|c| c.expansion_truncated)
    {
        if let Some(first) = groups.first_mut().and_then(|g| g.candidates.first_mut()) {
            first.expansion_truncated = true;
        }
    }
    let default_strategy = state.default_combo_strategy();
    let cursor_key = format!(
        "{combo_name}:{}",
        groups
            .iter()
            .flat_map(|g| g.candidates.iter())
            .map(|c| format!("{}/{}", c.provider, c.model))
            .collect::<Vec<_>>()
            .join(",")
    );
    let mut cands: Vec<Candidate> = order_groups_with_affinity(
        state,
        strategy.unwrap_or(&default_strategy),
        groups,
        features,
        &cursor_key,
        combo_name,
        affinity,
    )
    .into_iter()
    .flat_map(|group| group.candidates)
    .collect();
    for (position, candidate) in cands.iter_mut().enumerate() {
        candidate.position = position;
    }
    // The combo's declared strategy applies as-is. Steps that expanded the
    // scored free roster are marked `order_locked` while expanding, so
    // `order_candidates` protects their ranking instead of overriding the
    // whole combo — which is what used to freeze `round-robin` into
    // `priority` for every combo that merely *contained* an `auto/best-free`
    // step, making it always start at candidate #1.
    Some(cands)
}

/// One combo definition, as the resolver sees it.
struct ComboRef {
    providers: Vec<String>,
    /// The nested combo's own step metadata, so a nested expansion keeps its
    /// weights, labels and quota-only gates.
    targets: Vec<ComboTarget>,
    /// The nested combo's own strategy, applied to its members as a block.
    strategy: Option<String>,
}

/// Visits to charge for scanning `targets` step metadata: enabled
/// entries full price (each is indexed / yielded as a spec and charged
/// again there), disabled or empty entries at
/// [`DISABLED_SCAN_PER_VISIT`] per visit. Counting is itself the scan
/// being charged; that is sound because the charge is deducted before
/// any further expansion, so across occurrences total scan work is at
/// most `DISABLED_SCAN_PER_VISIT` x the visit budget plus one final
/// combo's targets (itself capped at ingestion).
fn target_scan_charge(targets: &[ComboTarget]) -> usize {
    let mut enabled = 0usize;
    let mut skipped = 0usize;
    for target in targets {
        if target.enabled && !target.target.trim().is_empty() {
            enabled += 1;
        } else {
            skipped += 1;
        }
    }
    enabled + skipped.div_ceil(DISABLED_SCAN_PER_VISIT)
}

/// Visits to charge for the entries a configured-expansion target scan
/// filters out (disabled/empty): yielded entries are charged as specs
/// in the recursion, filtered ones only at the discounted scan rate.
fn target_filtered_scan_charge(targets: &[ComboTarget]) -> usize {
    targets
        .iter()
        .filter(|t| !t.enabled || t.target.trim().is_empty())
        .count()
        .div_ceil(DISABLED_SCAN_PER_VISIT)
}

/// State shared by one top-level combo expansion, threaded through both
/// expanders (dispatch [`expand_groups_budgeted`] and configured
/// [`expand_configured`]) in place of the old bare candidate budget.
///
/// Constructed per top-level expansion and never reused across requests:
/// that lifetime is what makes its memos sound. The combo-definition
/// index snapshots definitions that cannot change mid-expansion, the
/// auto roster is keyed by canonical name because `fit` is fixed for the
/// life of the context (stored here at construction, so a future caller
/// cannot silently vary it mid-expansion and poison the memo), and the
/// keyed-provider set snapshots local-lane opt-in at first local spec.
struct ExpansionCtx {
    /// Dispatch candidates still allowed to materialise
    /// ([`MAX_EXPANDED_CANDIDATES`]); semantics unchanged.
    candidates_left: usize,
    /// Spec visits still allowed ([`MAX_EXPANSION_VISITS`] in
    /// production; tests inject a small limit).
    visits_left: usize,
    visits_used: usize,
    /// Expansion dropped work it would otherwise have materialised,
    /// from any source: visit-budget exhaustion, a spec that would
    /// materialise past the candidate cap (including auto-roster
    /// overflow), or a depth-blocked step that would yield members.
    /// One flag for all three, returned to the caller, because
    /// stamping the last materialised candidate is lossy — that
    /// candidate can be hidden-filtered, bare-model-filtered, or
    /// deduped away, and a depth drop can happen with no candidate
    /// materialised at all. The caller re-stamps the first survivor,
    /// so truncation is never silent while any candidate remains.
    /// A full candidate cap alone is NOT truncation: specs after an
    /// exact fit are still examined (visit-charged) so a trailing
    /// pruned/cycle/empty spec completes the unfolding, and only a
    /// spec that would actually materialise past the cap sets this.
    /// Cycle skips do NOT set this: a cycle step's members are
    /// already being expanded by the ancestor that named it, so the
    /// acyclic unfolding is member-complete (the cycle occurrence's
    /// pin/subset/label variant and weight share are not fielded;
    /// configured expansion still calls a cycle `unprovable` —
    /// deny-whole needs proof, a stricter standard).
    /// Schedule/local-lane pruning and depth-blocked empty steps
    /// likewise yield nothing to drop, so they are not truncation.
    truncated: bool,
    /// One warning per expansion, not per blocked spec: a planted
    /// diamond must not amplify into a log flood either.
    warned: bool,
    fit: Option<RequestFit>,
    /// Lazy combo-definition snapshot: built on first nested lookup, so
    /// leaf-only combos pay nothing. One store clone total per
    /// expansion, replacing a deep clone per nested spec. Its cost is
    /// proportional to store size and sits outside the visit bound
    /// (see [`MAX_EXPANSION_VISITS`]); under a concurrent edit nested
    /// definitions can come from a newer store generation than the
    /// top-level specs the caller fetched earlier — at most two
    /// generations per expansion, where per-node cloning mixed many.
    index: Option<std::collections::HashMap<String, std::rc::Rc<ComboRef>>>,
    /// Managed-store clone the caller already fetched (configured
    /// top-level), consumed by the lazy index build instead of cloning
    /// the store a second time.
    seed: Option<Vec<ManagedCombo>>,
    /// Auto rosters built once per canonical name per expansion;
    /// per-occurrence weight/metadata mutation applies to clones.
    auto_rosters: std::collections::HashMap<&'static str, std::rc::Rc<Vec<Candidate>>>,
    /// Keyed/opted-in provider ids, snapshotted lazily on the first
    /// local-lane spec. `providers_with_keys` scans credentials,
    /// registry ids, and every provider connection with allocations;
    /// calling it per local spec made a pruned local-lane diamond
    /// graph-x-store work charged as one visit per spec. Non-local
    /// specs never build it. Like the definition index, the snapshot
    /// is fixed for the expansion: a concurrent opt-in change applies
    /// from the next expansion, not mid-traversal.
    keyed_providers: Option<std::collections::HashSet<String>>,
    /// Builds of `keyed_providers` (0 or 1): the scan bound, pinned
    /// by tests the way `visits_used` pins the visit bound.
    keyed_provider_scans: usize,
    /// Provider-token resolutions memoised per token. The dynamic
    /// fallback in `resolve_provider_token` scans known provider ids
    /// (registry + connections); a diamond repeating one unknown or
    /// legacy-slug token — including one resolving to a pruned local
    /// lane, which materialises nothing to cap against — would pay
    /// that scan per spec. Distinct tokens still resolve once each.
    resolved_tokens: std::collections::HashMap<String, String>,
}

impl ExpansionCtx {
    fn new(visit_limit: usize) -> Self {
        Self {
            candidates_left: MAX_EXPANDED_CANDIDATES,
            visits_left: visit_limit,
            visits_used: 0,
            truncated: false,
            warned: false,
            fit: None,
            index: None,
            seed: None,
            auto_rosters: std::collections::HashMap::new(),
            keyed_providers: None,
            keyed_provider_scans: 0,
            resolved_tokens: std::collections::HashMap::new(),
        }
    }

    fn with_fit(mut self, fit: Option<RequestFit>) -> Self {
        self.fit = fit;
        self
    }

    /// Charge `n` visits. `false` means the budget is exhausted (and
    /// `truncated` is set): the caller must stop expanding and surface
    /// the truncation honestly rather than examine one more spec.
    fn charge(&mut self, n: usize) -> bool {
        if n > self.visits_left {
            self.visits_used += self.visits_left;
            self.visits_left = 0;
            self.truncated = true;
            return false;
        }
        self.visits_left -= n;
        self.visits_used += n;
        true
    }

    /// `true` exactly once per expansion: gate for depth/cycle/cap
    /// warnings so a blocked-spec diamond warns once, not per spec.
    fn warn_once(&mut self) -> bool {
        !std::mem::replace(&mut self.warned, true)
    }

    /// Nested-combo lookup through the lazy snapshot, with root
    /// resolution's precedence exactly: first enabled managed
    /// mirror wins, config combos only when the name is absent.
    fn combo(&mut self, state: &AppState, name: &str) -> Option<std::rc::Rc<ComboRef>> {
        if self.index.is_none() {
            let managed = self.seed.take().unwrap_or_else(|| state.combos.list());
            let mut index: std::collections::HashMap<String, std::rc::Rc<ComboRef>> =
                std::collections::HashMap::new();
            for combo in managed.into_iter().filter(|c| c.enabled) {
                let ManagedCombo {
                    name,
                    providers,
                    targets,
                    strategy,
                    ..
                } = combo;
                index.entry(name).or_insert_with(|| {
                    std::rc::Rc::new(ComboRef {
                        providers,
                        targets,
                        strategy,
                    })
                });
            }
            for combo in &state.config.combos {
                index
                    .entry(combo.name.clone())
                    .or_insert_with(|| {
                        std::rc::Rc::new(ComboRef {
                            providers: combo.providers.clone(),
                            targets: Vec::new(),
                            strategy: combo.strategy.clone(),
                        })
                    });
            }
            self.index = Some(index);
        }
        let bare = name.strip_prefix("combo/").unwrap_or(name);
        self.index.as_ref().and_then(|index| index.get(bare).cloned())
    }

    /// The `auto/*` roster for one canonical name, built once per
    /// expansion. Sound because `fit` is fixed on the context.
    fn auto_roster(
        &mut self,
        state: &AppState,
        canonical: &'static str,
    ) -> std::rc::Rc<Vec<Candidate>> {
        if let Some(roster) = self.auto_rosters.get(canonical) {
            return roster.clone();
        }
        let roster = std::rc::Rc::new(auto_candidates(state, canonical, self.fit));
        self.auto_rosters.insert(canonical, roster.clone());
        roster
    }

    /// [`local_lane_opted_in`] against the memoised keyed-provider
    /// set: one store scan per expansion, however many local-lane
    /// specs the graph plants. The registry `is_local` check stays
    /// per spec (a hash lookup) so non-local leaves never pay the
    /// scan at all.
    fn local_lane_opted_in(&mut self, state: &AppState, provider: &str) -> bool {
        if !state
            .registry
            .get(provider)
            .is_some_and(|entry| entry.is_local)
        {
            return true;
        }
        if self.keyed_providers.is_none() {
            self.keyed_provider_scans += 1;
            self.keyed_providers =
                Some(state.providers_with_keys().into_iter().collect());
        }
        self.keyed_providers
            .as_ref()
            .is_some_and(|ids| ids.contains(provider))
    }

    /// `AppState::resolve_provider_token` memoised per token for
    /// the life of the expansion (see `resolved_tokens`).
    fn resolve_provider_token(&mut self, state: &AppState, token: &str) -> String {
        if let Some(provider) = self.resolved_tokens.get(token) {
            return provider.clone();
        }
        let provider = state.resolve_provider_token(token);
        self.resolved_tokens
            .insert(token.to_string(), provider.clone());
        provider
    }
}

/// Configured members of the combo a request names, for deny-whole
/// scope judgment (Pedro: a restricted key reaching any combo
/// member outside its allow lists is refused whole, never narrowed
/// to the allowed members).
///
/// Judged as configured, before request-time pruning: hidden,
/// schedule-inactive, free-lane-off, local-lane-unopted, pin/subset
/// unavailable and quota-only members all count — pruning them
/// first silently narrowed the combo for exactly the keys the
/// deny-whole rule protects. Explicit exceptions, the only ones:
/// disabled combos/steps are not configured members (the operator
/// removed them), and a bare-model claim (request names a model a
/// combo declares, not the combo) is not a combo request — it can
/// only ever serve the named model, judged as a candidate.
/// `auto/*` members are the live roster with no request-fit filter.
/// Nested combos expand recursively; a cycle, depth overflow, or a
/// distinct-member count past the cap sets `unprovable` — the caller
/// must deny rather than guess the tail was in scope. Duplicate
/// members count once: the providers/targets union mirrors every
/// structured step, and a repeated nested step re-fields its members,
/// so counting occurrences false-denied provable combos whose
/// distinct members fit the cap. Traversal itself stays bounded by
/// the visit budget, so an unexamined tail is still `unprovable`
/// however many duplicates were seen before it.
pub struct ConfiguredMembers {
    pub members: Vec<(String, String)>,
    pub unprovable: bool,
    seen: std::collections::HashSet<(String, String)>,
}

const MAX_CONFIGURED_MEMBERS: usize = 4096;

pub fn configured_members(state: &AppState, model_str: &str) -> Option<ConfiguredMembers> {
    let aliased;
    let model_str = match state.model_aliases.resolve(model_str) {
        Some(target) => {
            aliased = target;
            aliased.as_str()
        }
        None => model_str,
    };
    let mut out = ConfiguredMembers {
        members: Vec::new(),
        unprovable: false,
        seen: std::collections::HashSet::new(),
    };
    let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
    if let Some(canonical) = canonical_auto_name(model_str) {
        let roster = ctx.auto_roster(state, canonical);
        for candidate in roster.iter() {
            if !ctx.charge(1) {
                out.unprovable = true;
                break;
            }
            push_configured(&mut out, candidate.provider.clone(), candidate.model.clone());
            if out.unprovable {
                break;
            }
        }
        return Some(out);
    }
    let requested = model_str.strip_prefix("combo/").unwrap_or(model_str);
    // Every enabled mirror of the named combo: resolution serves
    // the first mirror that fields a candidate, so judging only one
    // mirror could bless a chain another mirror actually serves.
    // Mirror spec lists are collected first so the store clone fetched
    // here can seed the expansion index instead of being cloned again
    // per nested lookup.
    let managed = state.combos.list();
    let mut mirror_specs: Vec<Vec<String>> = Vec::new();
    for combo in managed.iter().filter(|c| c.enabled && c.name == requested) {
        // Dispatch expands `providers`; stale `targets` are
        // metadata. Judge the union or a providers-only member
        // escapes deny-whole scope entirely.
        let mut specs: Vec<String> = combo.providers.clone();
        specs.extend(
            combo
                .targets
                .iter()
                .filter(|t| t.enabled && !t.target.trim().is_empty())
                .map(|t| t.target.clone()),
        );
        mirror_specs.push(specs);
    }
    let config_specs: Vec<&Vec<String>> = state
        .config
        .combos
        .iter()
        .filter(|combo| combo.name == requested)
        .map(|combo| &combo.providers)
        .collect();
    let found = !mirror_specs.is_empty() || !config_specs.is_empty();
    if !found {
        return None;
    }
    ctx.seed = Some(managed);
    // Once `unprovable` is set the verdict is deny regardless of the
    // partial member list, so every level returns immediately instead
    // of burning CPU after the answer is already known.
    for specs in &mirror_specs {
        if out.unprovable {
            break;
        }
        let mut chain = vec![requested.to_string()];
        expand_configured(
            state,
            &mut specs.iter().map(|spec| spec.as_str()),
            requested,
            0,
            &mut chain,
            &mut out,
            &mut ctx,
        );
    }
    for specs in config_specs {
        if out.unprovable {
            break;
        }
        let mut chain = vec![requested.to_string()];
        expand_configured(
            state,
            &mut specs.iter().map(|spec| spec.as_str()),
            requested,
            0,
            &mut chain,
            &mut out,
            &mut ctx,
        );
    }
    Some(out)
}

fn push_configured(out: &mut ConfiguredMembers, provider: String, model: String) {
    let member = (provider, model);
    if out.seen.contains(&member) {
        return;
    }
    if out.members.len() >= MAX_CONFIGURED_MEMBERS {
        out.unprovable = true;
        return;
    }
    out.seen.insert(member.clone());
    out.members.push(member);
}

fn expand_configured(
    state: &AppState,
    // Type-erased: the recursive call chains provider+target
    // iterators, and a generic parameter made each recursion level
    // instantiate a deeper Chain type until the compiler's
    // recursion limit rejected the crate.
    specs: &mut dyn Iterator<Item = &str>,
    member_model: &str,
    depth: usize,
    chain: &mut Vec<String>,
    out: &mut ConfiguredMembers,
    ctx: &mut ExpansionCtx,
) {
    for spec in specs {
        if out.unprovable {
            return;
        }
        // Charge before any skip path (empty, auto, cycle, depth): a
        // diamond of pruned specs materialises no member to charge, so
        // the visit itself is what bounds the traversal. Exhaustion is
        // `unprovable` — deny, never guess the tail was in scope.
        if !ctx.charge(1) {
            out.unprovable = true;
            if ctx.warn_once() {
                tracing::warn!("configured combo expansion visit budget exhausted; members unprovable");
            }
            return;
        }
        let spec = spec.trim();
        if spec.is_empty() {
            continue;
        }
        let spec_name = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec);
        let (provider, model, _weight) = parse_provider_spec(spec);
        let is_provider = state.registry.contains(&provider);
        if !is_provider {
            if let Some(canonical) = canonical_auto_name(spec_name) {
                // An empty roster yields no member at any depth, so
                // depth-blocking it proves nothing is missing; only a
                // roster that would field members is `unprovable`.
                // The roster is memoised, so checking first costs one
                // build per expansion, not per occurrence.
                let roster = ctx.auto_roster(state, canonical);
                if roster.is_empty() {
                    continue;
                }
                if depth >= MAX_COMBO_DEPTH {
                    out.unprovable = true;
                    return;
                }
                for candidate in roster.iter() {
                    if !ctx.charge(1) {
                        out.unprovable = true;
                        return;
                    }
                    push_configured(
                        out,
                        candidate.provider.clone(),
                        candidate.model.clone(),
                    );
                    if out.unprovable {
                        return;
                    }
                }
                continue;
            }
            let bare = spec_name.strip_prefix("combo/").unwrap_or(spec_name);
            // Chain membership is decided by the name alone, before the
            // index lookup; chain spelling (bare name) is unchanged.
            if chain.iter().any(|name| name == bare) {
                out.unprovable = true;
                return;
            }
            if let Some(nested) = ctx.combo(state, spec_name) {
                // An inner combo with no yieldable spec (empty, or
                // only disabled/empty targets — configured expansion
                // skips empty specs) has no member to prove at any
                // depth. Charge the scans that prove it (empty specs
                // at the per-spec rate recursion would have charged,
                // filtered targets at the discounted rate) or a
                // disabled-heavy empty diamond scans for free per
                // occurrence. A non-empty inner past the depth cap
                // stays `unprovable`: probing it would recurse past
                // the bound that keeps planted chains off the stack.
                if nested.providers.iter().all(|spec| spec.trim().is_empty())
                    && nested
                        .targets
                        .iter()
                        .all(|t| !t.enabled || t.target.trim().is_empty())
                {
                    if !ctx.charge(
                        target_filtered_scan_charge(&nested.targets)
                            + nested.providers.len(),
                    ) {
                        out.unprovable = true;
                        if ctx.warn_once() {
                            tracing::warn!("configured combo expansion visit budget exhausted; members unprovable");
                        }
                        return;
                    }
                    continue;
                }
                if depth >= MAX_COMBO_DEPTH {
                    out.unprovable = true;
                    return;
                }
                // The target filter below scans every target but only
                // yields enabled ones; charge the filtered entries at
                // the discounted scan rate or a disabled-heavy nested
                // combo is an uncharged amplifier per occurrence.
                if !ctx.charge(target_filtered_scan_charge(&nested.targets)) {
                    out.unprovable = true;
                    if ctx.warn_once() {
                        tracing::warn!("configured combo expansion visit budget exhausted; members unprovable");
                    }
                    return;
                }
                chain.push(bare.to_string());
                // Providers first, then enabled targets — the same union
                // order as before, iterated in place instead of building
                // a fresh spec vector per occurrence.
                expand_configured(
                    state,
                    &mut nested
                        .providers
                        .iter()
                        .map(|spec| spec.as_str())
                        .chain(
                            nested
                                .targets
                                .iter()
                                .filter(|t| t.enabled && !t.target.trim().is_empty())
                                .map(|t| t.target.as_str()),
                        ),
                    member_model,
                    depth + 1,
                    chain,
                    out,
                    ctx,
                );
                chain.pop();
                if out.unprovable {
                    return;
                }
                continue;
            }
        }
        let provider = ctx.resolve_provider_token(state, &provider);
        push_configured(
            out,
            provider,
            model.unwrap_or_else(|| member_model.to_string()),
        );
    }
}

/// A local lane (Ollama / LM Studio / a compatible id on a loopback base)
/// is dialable only when the operator opted it in with an enabled
/// connection or credential — exactly the set `providers_with_keys`
/// reports. Registration alone, an env key, or a disabled credential must
/// never turn an unrestricted API key into a POST to the operator's
/// loopback runtime. Single-check callers use this directly; combo
/// expansion uses [`ExpansionCtx::local_lane_opted_in`], the same
/// verdict against a per-expansion memoised set.
fn local_lane_opted_in(state: &AppState, provider: &str) -> bool {
    !state
        .registry
        .get(provider)
        .is_some_and(|entry| entry.is_local)
        || state.providers_with_keys().iter().any(|id| id == provider)
}

/// Drop duplicate leaf steps (same provider/model/account restriction),
/// summing their weights so a weighted combo keeps the declared share.
/// Duplicates otherwise burn attempt budget re-trying an identical target.
///
/// `quota_only` is not part of the identity: the same target named
/// normally and as a quota-only reserve is one set of lanes, not two.
/// Keeping both let the reserve copy redraw the exact credential the
/// normal copy just dispatched — its soft cooldowns only soft-skip the
/// reserve in the normal pass, and the half-open probe then dispatches
/// it. The normal copy wins in either declaration order (a reserve
/// declared first must not park a target the operator also named
/// normally); distinct pins/subsets — a reserve on a sibling
/// connection — stay separate. The subset is a membership set, so it
/// compares canonicalised (sorted, deduped) exactly as
/// [`Candidate::identity`] spells it: `[b, a, a]` and `[a, b]` restrict
/// to the same lanes.
fn dedupe_groups(groups: Vec<StepGroup>) -> Vec<StepGroup> {
    fn same_subset(a: &[String], b: &[String]) -> bool {
        fn canonical(ids: &[String]) -> Vec<&str> {
            let mut ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        }
        canonical(a) == canonical(b)
    }
    let mut out: Vec<StepGroup> = Vec::with_capacity(groups.len());
    for mut group in groups {
        if group.candidates.len() == 1 && !group.order_locked {
            let candidate = &group.candidates[0];
            if let Some(index) = out.iter().position(|g: &StepGroup| {
                g.candidates.len() == 1
                    && !g.order_locked
                    && g.candidates[0].provider == candidate.provider
                    && g.candidates[0].model == candidate.model
                    && g.candidates[0].pinned_connection_id == candidate.pinned_connection_id
                    && same_subset(
                        &g.candidates[0].allowed_connection_ids,
                        &candidate.allowed_connection_ids,
                    )
                    && g.candidates[0].hidden == candidate.hidden
            }) {
                if out[index].candidates[0].quota_only && !candidate.quota_only {
                    // Normal copy declared after its reserve twin:
                    // keep the normal copy at its own position, with
                    // the summed declared weight.
                    let existing = out.remove(index);
                    group.weight = (existing.weight + group.weight).min(1_000_000.0);
                    group.candidates[0].weight = (existing.candidates[0].weight
                        + group.candidates[0].weight)
                        .min(1_000_000.0);
                    group.candidates[0].expansion_truncated |=
                        existing.candidates[0].expansion_truncated;
                    out.push(group);
                } else {
                    let existing = &mut out[index];
                    existing.weight = (existing.weight + group.weight).min(1_000_000.0);
                    existing.candidates[0].weight =
                        (existing.candidates[0].weight + candidate.weight).min(1_000_000.0);
                    existing.candidates[0].expansion_truncated |= candidate.expansion_truncated;
                }
                continue;
            }
        }
        out.push(group);
    }
    out
}

/// Expand a combo's step list into step blocks of concrete candidates.
///
/// Each step is one of:
/// * `provider` or `provider/model` (optionally `=weight`) — a leaf target;
/// * an `auto/*` virtual combo id — expanded by [`auto_candidates`];
/// * another combo's name (or `combo/<name>`) — expanded recursively.
///
/// Nested expansion is bounded by [`MAX_COMBO_DEPTH`], by the chain already
/// on the stack, and by the [`ExpansionCtx`] candidate + visit budgets, so
/// a combo that references itself (directly or through a cycle) or fans
/// out into a diamond of pruned steps resolves to nothing extra instead
/// of looping or traversing without bound. Weights multiply down the
/// chain. Returns the groups and whether the expansion truncated
/// (visit budget, candidate cap, or depth — see
/// [`ExpansionCtx::truncated`]; the caller stamps
/// `expansion_truncated` on the first
/// surviving candidate; with no candidate there is nothing to stamp and
/// the empty resolution fails closed as before).
#[allow(clippy::too_many_arguments)]
fn expand_groups(
    state: &AppState,
    specs: &[String],
    targets: &[ComboTarget],
    member_model: &str,
    depth: usize,
    chain: &mut Vec<String>,
    combo_name: &str,
    fit: Option<RequestFit>,
    features: Option<&RequestFeatures>,
    affinity: Option<&OrderAffinity>,
) -> (Vec<StepGroup>, bool) {
    let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS).with_fit(fit);
    expand_groups_in(
        state,
        specs,
        targets,
        member_model,
        depth,
        chain,
        combo_name,
        features,
        affinity,
        &mut ctx,
    )
}

/// One root attempt inside a shared [`ExpansionCtx`]: the visit
/// budget and every memo (definition snapshot, auto roster,
/// keyed-provider set, resolved tokens) carry across roots, so a
/// request trying many planted diamond roots pays one budget and
/// one store snapshot total, exactly as configured-members shares
/// its context across mirrors. The candidate cap and truncation
/// verdict are per root: a mirror whose materialised candidates
/// were all filtered away must not starve a healthy sibling
/// mirror of its own cap, and the serving root's truncation flag
/// describes its own chain. Total materialisation stays bounded
/// regardless — every materialised candidate is visit-charged
/// before it exists, so discarded roots cannot clone past the
/// shared visit budget.
#[allow(clippy::too_many_arguments)]
fn expand_groups_in(
    state: &AppState,
    specs: &[String],
    targets: &[ComboTarget],
    member_model: &str,
    depth: usize,
    chain: &mut Vec<String>,
    combo_name: &str,
    features: Option<&RequestFeatures>,
    affinity: Option<&OrderAffinity>,
    ctx: &mut ExpansionCtx,
) -> (Vec<StepGroup>, bool) {
    ctx.candidates_left = MAX_EXPANDED_CANDIDATES;
    ctx.truncated = false;
    let mut groups = expand_groups_budgeted(
        state,
        specs,
        targets,
        member_model,
        depth,
        chain,
        combo_name,
        features,
        affinity,
        ctx,
    );
    if ctx.truncated {
        if let Some(first) = groups.first_mut().and_then(|g| g.candidates.first_mut()) {
            first.expansion_truncated = true;
        }
    }
    (groups, ctx.truncated)
}

#[allow(clippy::too_many_arguments, clippy::only_used_in_recursion)]
fn expand_groups_budgeted(
    state: &AppState,
    specs: &[String],
    targets: &[ComboTarget],
    member_model: &str,
    depth: usize,
    chain: &mut Vec<String>,
    combo_name: &str,
    features: Option<&RequestFeatures>,
    affinity: Option<&OrderAffinity>,
    ctx: &mut ExpansionCtx,
) -> Vec<StepGroup> {
    let mut out: Vec<StepGroup> = Vec::new();
    if specs.is_empty() {
        return out;
    }
    // The metadata index below is rebuilt per recursive call at
    // O(targets); charge it to the same visit budget or a diamond of
    // target-carrying combos re-opens the amplifier through the index.
    // Enabled entries full price, disabled/empty at the discounted
    // scan rate: 1:1 charging false-truncated legal disabled-heavy
    // aggregators whose enabled chain is tiny.
    if !ctx.charge(target_scan_charge(targets)) {
        if ctx.warn_once() {
            tracing::warn!(combo = %combo_name, "combo expansion visit budget exhausted; remaining steps skipped");
        }
        return out;
    }
    let now = crate::router::schedule::now_unix();
    // Index step metadata once: imported aggregator combos carry hundreds
    // of steps, and a linear find per spec made expansion quadratic.
    // Metadata is positional: the same target may appear as several steps
    // with different pins/labels/weights/schedules, so each occurrence
    // consumes the next matching step in declaration order instead of
    // every duplicate inheriting the first step's metadata. Disabled
    // steps never reach `specs` (member_specs filters them), so they are
    // excluded here or a disabled duplicate would eat the enabled one's
    // metadata.
    let mut meta_by_target: std::collections::HashMap<
        &str,
        std::collections::VecDeque<&ComboTarget>,
    > = std::collections::HashMap::with_capacity(targets.len());
    for target in targets.iter().filter(|target| target.enabled) {
        meta_by_target
            .entry(target.target.as_str())
            .or_default()
            .push_back(target);
    }
    'specs: for spec in specs {
        // A full candidate cap alone is not truncation: remaining
        // specs are still examined (visit-charged below) so an exact
        // fit followed only by pruned/cycle/empty specs completes
        // whole, and the first spec that would actually materialise
        // past the cap sets `truncated` at its materialisation point
        // (leaf guard / auto-roster overflow). Once truncation is
        // already known and the cap is full, the output cannot grow
        // and the verdict cannot change, so stop probing — this also
        // unwinds every enclosing frame the same way.
        if ctx.candidates_left == 0 && ctx.truncated {
            break;
        }
        // Charge before any skip path (schedule, local lane, cycle,
        // depth, empty inner): pruned specs materialise no candidate to
        // charge, so the visit itself bounds the traversal.
        if !ctx.charge(1) {
            if ctx.warn_once() {
                tracing::warn!(combo = %combo_name, "combo expansion visit budget exhausted; remaining steps skipped");
            }
            if let Some(last) = out.last_mut().and_then(|g| g.candidates.last_mut()) {
                last.expansion_truncated = true;
            }
            break;
        }
        let (provider, model, weight) = parse_provider_spec(spec);
        let spec_name = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec.as_str());
        // A registered provider always wins: `openai-compatible-*` ids can look
        // like anything, and a leaf target must never be reinterpreted.
        let is_provider = state.registry.contains(&provider);
        // Per-target metadata from the dashboard step (steps.ts@v3.8.55). A
        // non-zero `weight` on the step wins over the `=n` suffix in the spec,
        // because the dashboard writes both and the structured field is newer.
        let meta = meta_by_target
            .get_mut(spec.as_str())
            .and_then(|queue| queue.pop_front())
            .or_else(|| {
                meta_by_target
                    .get_mut(spec_name)
                    .and_then(|queue| queue.pop_front())
            });
        // Active hours drop the step entirely for this request
        // (`endpointCapabilities.ts@v3.8.55:164-168`).
        if let Some(schedule) = meta.and_then(|t| t.schedule.as_ref()) {
            if !schedule.is_active_at(now) {
                tracing::debug!(combo = %combo_name, step = %spec, "step is outside its active hours; skipped");
                continue;
            }
        }
        let weight = match meta {
            Some(t) if t.weight.is_finite() && t.weight > 0.0 => t.weight.min(100.0),
            _ => weight,
        };

        if !is_provider {
            if let Some(canonical) = canonical_auto_name(spec_name) {
                // The roster is built once per expansion and memoised
                // on the context; each occurrence clones only what it
                // materialises, so per-occurrence weight/metadata
                // never leaks back. Checking it before the depth cap
                // costs that one memoised build: an empty roster
                // yields nothing at any depth, so depth-blocking it
                // drops nothing and is not truncation.
                let roster = ctx.auto_roster(state, canonical);
                if roster.is_empty() {
                    continue;
                }
                if depth >= MAX_COMBO_DEPTH {
                    if ctx.warn_once() {
                        tracing::warn!(combo = %combo_name, step = %spec, "combo step exceeds the nesting depth; skipped");
                    }
                    ctx.truncated = true;
                    if let Some(last) = out.last_mut().and_then(|g| g.candidates.last_mut()) {
                        last.expansion_truncated = true;
                    }
                    continue;
                }
                // The scored free roster's order *is* its ranking: mark
                // those candidates so the enclosing combo's strategy
                // cannot rotate or shuffle them away (only this step,
                // not the whole combo).
                let roster_locked = canonical == "auto/free";
                let roster_len = roster.len().max(1) as f64;
                for roster_candidate in roster.iter() {
                    if ctx.candidates_left == 0 {
                        // Roster candidates remain unmaterialised:
                        // truncation, even when this auto step is the
                        // last spec and the outer cap check never runs.
                        ctx.truncated = true;
                        if let Some(last) =
                            out.last_mut().and_then(|g| g.candidates.last_mut())
                        {
                            last.expansion_truncated = true;
                        }
                        break;
                    }
                    // Charge the roster scan itself, not only what
                    // materialises, or repeated auto steps examine the
                    // whole roster per occurrence for free.
                    if !ctx.charge(1) {
                        if ctx.warn_once() {
                            tracing::warn!(combo = %combo_name, "combo expansion visit budget exhausted; remaining steps skipped");
                        }
                        if let Some(last) =
                            out.last_mut().and_then(|g| g.candidates.last_mut())
                        {
                            last.expansion_truncated = true;
                        }
                        break 'specs;
                    }
                    ctx.candidates_left -= 1;
                    let mut candidate = roster_candidate.clone();
                    candidate.weight *= weight / roster_len;
                    candidate.combo = Some(combo_name.to_string());
                    candidate.order_locked = roster_locked;
                    if let Some(meta) = meta {
                        candidate.hidden |= meta.hidden;
                        candidate.quota_only |= meta.fallback_only_on_quota_exhaustion;
                        if candidate.label.is_none() {
                            candidate.label = meta.label.clone();
                        }
                        if candidate.pinned_connection_id.is_none() {
                            candidate.pinned_connection_id = meta.connection_id.clone();
                        }
                        // Innermost subset wins: an outer step's subset only
                        // applies when the expanded candidate carries none.
                        if candidate.allowed_connection_ids.is_empty() {
                            candidate.allowed_connection_ids = meta.allowed_connection_ids.clone();
                        }
                    }
                    out.push(StepGroup {
                        weight: candidate.weight,
                        order_locked: roster_locked,
                        candidates: vec![candidate],
                    });
                }
                continue;
            }

            // Chain membership is decided by the canonical (bare)
            // name alone, before the index lookup — the same
            // spelling the index lookup and configured expansion
            // use, so `A` and `combo/A` are one chain entry, not
            // two levels of recursion before the cycle is seen.
            let bare = spec_name.strip_prefix("combo/").unwrap_or(spec_name);
            if chain
                .iter()
                .any(|name| name.strip_prefix("combo/").unwrap_or(name) == bare)
            {
                if ctx.warn_once() {
                    tracing::warn!(combo = %combo_name, step = %spec, "combo step would form a cycle; skipped");
                }
                // Not truncation (see `ExpansionCtx::truncated`): the
                // ancestor already expanding this combo fields its
                // members, so nothing is dropped from the unfolding.
                continue;
            }
            if let Some(nested) = ctx.combo(state, spec_name) {
                // An empty inner combo yields nothing at any depth,
                // so depth-blocking it drops nothing. A non-empty
                // inner past the depth cap stays truncation even if
                // its steps would all prune: probing that would
                // recurse past the bound that keeps planted chains
                // off the stack.
                if nested.providers.is_empty() {
                    continue;
                }
                if depth >= MAX_COMBO_DEPTH {
                    if ctx.warn_once() {
                        tracing::warn!(combo = %combo_name, step = %spec, "combo step exceeds the nesting depth; skipped");
                    }
                    ctx.truncated = true;
                    if let Some(last) = out.last_mut().and_then(|g| g.candidates.last_mut()) {
                        last.expansion_truncated = true;
                    }
                    continue;
                }
                chain.push(bare.to_string());
                let inner = expand_groups_budgeted(
                    state,
                    &nested.providers,
                    &nested.targets,
                    member_model,
                    depth + 1,
                    chain,
                    combo_name,
                    features,
                    affinity,
                    ctx,
                );
                chain.pop();
                // The nested combo's own strategy orders its members first;
                // the resulting block is then one step of this combo.
                let default_strategy = state.default_combo_strategy();
                // Affinity cap window is the outermost combo's: serve
                // credit names that combo, so nested ordering must
                // read the same window it will be credited to — a
                // nested-name window was read forever and credited
                // never, so nested affinity could never cap.
                // Affinity pin/stats belong to the outermost combo
                // only: pinning here too double-counted
                // combo_selections/broken/capped per request and
                // let a nested pin fight the outer verdict.
                let ordered = order_groups_with_affinity(
                    state,
                    nested.strategy.as_deref().unwrap_or(&default_strategy),
                    dedupe_groups(visible_groups(state, inner)),
                    features,
                    spec_name,
                    combo_name,
                    None,
                );
                let mut candidates: Vec<Candidate> = ordered
                    .into_iter()
                    .flat_map(|group| group.candidates)
                    .collect();
                if candidates.is_empty() {
                    continue;
                }
                for candidate in &mut candidates {
                    candidate.weight = (candidate.weight * weight).min(1_000_000.0);
                    if let Some(meta) = meta {
                        candidate.hidden |= meta.hidden;
                        candidate.quota_only |= meta.fallback_only_on_quota_exhaustion;
                        if candidate.label.is_none() {
                            candidate.label = meta.label.clone();
                        }
                        // Innermost explicit pin wins: a nested step's own
                        // pin is more specific than the enclosing step's.
                        if candidate.pinned_connection_id.is_none() {
                            candidate.pinned_connection_id = meta.connection_id.clone();
                        }
                        // Innermost subset wins: an outer step's subset only
                        // applies when the expanded candidate carries none.
                        if candidate.allowed_connection_ids.is_empty() {
                            candidate.allowed_connection_ids = meta.allowed_connection_ids.clone();
                        }
                    }
                }
                // The block's weighted share is the step's weight, not the
                // sum of its members: a 10-member block at step weight 1
                // must not take 10/11 of the draws against a leaf at 1.
                let block_weight = weight;
                out.push(StepGroup {
                    // A block made only of ranked free-roster steps is itself
                    // a ranking: the enclosing strategy must not move it.
                    order_locked: candidates.iter().all(|c| c.order_locked),
                    candidates,
                    weight: block_weight,
                });
                continue;
            }
        }

        // A combo step may name a provider by its model-id prefix
        // (`cf/model`); the candidate carries the canonical provider.
        // Combo/auto steps already expanded above, so this only ever
        // rewrites a leaf provider token.
        let provider = ctx.resolve_provider_token(state, &provider);
        // Naming a local lane in a combo is not itself the opt-in: without
        // an enabled connection/credential for it the step is dropped, so
        // an imported or stale combo cannot dial loopback on its own.
        // Judged against the context's memoised keyed-provider set, so
        // a diamond of pruned local steps pays one store scan total.
        if !ctx.local_lane_opted_in(state, &provider) {
            tracing::debug!(combo = %combo_name, step = %spec, "local lane has no enabled connection/credential; skipped");
            continue;
        }
        // Materialisation point for the candidate cap: only a leaf
        // that would actually field a candidate past the cap is
        // truncation. Pruned/cycle/empty specs after an exact fit
        // never reach here, so they complete the unfolding whole.
        if ctx.candidates_left == 0 {
            if ctx.warn_once() {
                tracing::warn!(combo = %combo_name, "combo expansion candidate cap reached; remaining steps skipped");
            }
            ctx.truncated = true;
            if let Some(last) = out.last_mut().and_then(|g| g.candidates.last_mut()) {
                last.expansion_truncated = true;
            }
            break;
        }
        ctx.candidates_left -= 1;
        out.push(StepGroup {
            weight,
            order_locked: false,
            candidates: vec![Candidate {
                provider,
                model: model.unwrap_or_else(|| member_model.to_string()),
                combo: Some(combo_name.to_string()),
                position: 0,
                weight,
                order_locked: false,
                label: meta.and_then(|t| t.label.clone()),
                hidden: meta.is_some_and(|t| t.hidden),
                quota_only: meta.is_some_and(|t| t.fallback_only_on_quota_exhaustion),
                decision_reason: None,
                pinned_connection_id: meta.and_then(|t| t.connection_id.clone()),
                allowed_connection_ids: meta
                    .map(|t| t.allowed_connection_ids.clone())
                    .unwrap_or_default(),
                expansion_truncated: false,
                promoted_over_blocked: false,
            }],
        });
    }
    out
}

/// `model_str` names a combo where every step is outside its active hours right
/// now.
///
/// Upstream answers 503 `combo_schedule_inactive` in that case
/// (`endpointCapabilities.ts@v3.8.55:231-236`), which tells the caller the combo
/// exists and will serve again later — unlike the 404 an unknown model gets.
pub fn combo_inactive_now(state: &AppState, model_str: &str) -> bool {
    let requested = model_str.strip_prefix("combo/").unwrap_or(model_str);
    let managed = state
        .combos
        .list()
        .into_iter()
        .find(|c| c.enabled && c.name == requested)
        .map(|c| (c.providers, c.targets));
    let from_config = state
        .config
        .combos
        .iter()
        .find(|c| c.name == requested)
        .map(|c| (c.providers.clone(), Vec::new()));
    let Some((providers, targets)) = managed.or(from_config) else {
        return false;
    };
    if providers.is_empty() && targets.is_empty() {
        return false;
    }
    let now = crate::router::schedule::now_unix();
    let mut saw_schedule = false;
    let steps: Vec<Option<&crate::router::schedule::TargetSchedule>> = if targets.is_empty() {
        vec![None; providers.len()]
    } else {
        targets
            .iter()
            .filter(|t| t.enabled && !t.target.is_empty())
            .map(|t| t.schedule.as_ref())
            .collect()
    };
    if steps.is_empty() {
        return false;
    }
    for schedule in steps {
        match schedule {
            None => return false, // a step with no active hours always serves
            Some(schedule) => {
                saw_schedule = true;
                if schedule.is_active_at(now) {
                    return false;
                }
            }
        }
    }
    saw_schedule
}

fn visible_groups(state: &AppState, mut groups: Vec<StepGroup>) -> Vec<StepGroup> {
    for group in groups.iter_mut() {
        group
            .candidates
            .retain(|candidate| !state.model_is_hidden(&candidate.provider, &candidate.model));
        // Block weight is the step's share, not the sum of members:
        // recomputing it favoured nested/auto blocks by member count.
        if group.candidates.len() == 1 {
            group.weight = group.candidates[0].weight;
        }
    }
    groups.retain(|group| !group.candidates.is_empty());
    groups
}

/// The candidate pool of one `auto/*` virtual combo.
///
/// Every provider contributes its **best** model that can actually hold this
/// request, not merely the first one it happens to list: the old behaviour
/// picked `models_for_provider(..).first()` (alphabetical) and paid no attention
/// to size, so a short prompt could land on the largest model and a long one on
/// a model that cannot fit it at all.
fn auto_candidates(state: &AppState, model_str: &str, fit: Option<RequestFit>) -> Vec<Candidate> {
    // `auto/best-free` / `auto/free` mean zero-cost only: the roster is
    // discovered (OpenCode Zen) or inferred (models.dev cost + name), so a
    // newly published free model joins the chain without any edit here.
    if AUTO_FREE_COMBO_NAMES.contains(&model_str) {
        let free = free_candidates(state, model_str);
        // The zero-cost promise is the whole point of this virtual combo: a
        // request that asks for `auto/best-free` must never be routed to a
        // paid model. When the roster is empty — its own gate parked the lane,
        // or the directory lists nothing — the honest answer is "no free
        // model available", not a silent fall-through to the paid pool.
        if free.is_empty() {
            tracing::warn!(
                combo = %model_str,
                "no free candidate is available (lane parked or roster empty); refusing to fall back to paid models"
            );
            return Vec::new();
        }
        let fitting = free
            .into_iter()
            .filter(|candidate| candidate_fits(state, &candidate.provider, &candidate.model, fit))
            .collect::<Vec<_>>();
        if !fitting.is_empty() {
            return fitting;
        }
        // Nothing fits: keep the scored chain so the caller's own fit test
        // can report the honest context-size error instead of "no model".
        return free_candidates(state, model_str);
    }
    // Build the chain under a fit filter. When every model is filtered out,
    // the empty chain makes the caller see `resolved_any == false` and report
    // 404 `model_not_found` — for a request that is merely too large. The
    // free branch already falls back to its unfiltered chain for exactly this
    // reason; the paid `auto/*` branch needs the same, so the caller's own
    // fit test can report `context_length_exceeded` instead.
    // One grouped connection scan for every keyed provider, shared
    // by both build passes: `models_for_provider` per provider
    // rescanned the whole store per provider, and the per-model
    // `model_is_hidden` filter rescanned it again per model even
    // though the grouped lists already exclude hidden models.
    let providers = state.providers_with_keys();
    let models_by_provider = state.models_for_providers(&providers);
    let build = |fit: Option<RequestFit>| -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        for provider in &providers {
            let models: Vec<String> = models_by_provider
                .get(provider)
                .map(Vec::as_slice)
                .unwrap_or_default()
                .iter()
                .filter(|model| candidate_fits(state, provider, model, fit))
                .cloned()
                .collect();
            if models.is_empty() {
                // No model of this provider can hold the request: proposing one
                // would only produce a guaranteed context failure.
                continue;
            }
            // Rank by context width, then name, and take the provider's best.
            let Some(model) = rank_models(state, provider, models).into_iter().next() else {
                continue;
            };
            out.push(Candidate {
                provider: provider.clone(),
                model,
                combo: Some(model_str.to_string()),
                position: out.len(),
                weight: 1.0,
                order_locked: false,
                label: None,
                hidden: false,
                quota_only: false,
                decision_reason: None,
                pinned_connection_id: None,
                allowed_connection_ids: Vec::new(),
                expansion_truncated: false,
                promoted_over_blocked: false,
            });
        }
        out
    };

    let filtered = build(fit);
    if filtered.is_empty() && fit.is_some() {
        // Nothing fits: keep the unfiltered chain so the honest context-size
        // error reaches the caller instead of a misleading 404.
        return build(None);
    }
    filtered
}

/// Can an unrestricted `auto/*` step serve `provider`? This is the
/// combo-usage (delete-warning) view of [`auto_candidates`], answered
/// for one provider without building the whole roster per dashboard
/// card. `auto/best` is exact: the roster holds one candidate per
/// keyed provider with a non-hidden model. `auto/free` counts every
/// keyed provider with a non-hidden zero-cost model: dispatch ranks
/// that pool and caps it at [`AUTO_FREE_MAX_CANDIDATES`], but a
/// provider ranked past the cap today enters the roster when a
/// higher-ranked model retires, so warning on it is the safe side
/// (the same reason disabled combos/steps and unknown pins count).
pub fn auto_usage_contains(state: &AppState, canonical: &str, provider: &str) -> bool {
    if !state.providers_with_keys().iter().any(|id| id == provider) {
        return false;
    }
    // models_for_provider already excludes exactly the hidden
    // models model_is_hidden rescanned the store for per model
    // (the enabled connections' hidden_models union for this
    // provider), so no per-model hidden check remains.
    let models = state.models_for_provider(provider);
    if canonical == "auto/free" {
        let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
        models
            .iter()
            .any(|model| is_free_model_with(&merged_free, provider, model))
    } else {
        !models.is_empty()
    }
}

/// Parse against the live prefix registry (custom prefixes, catalogue
/// defaults, static aliases, dynamic registry ids) — see
/// [`AppState::parse_model`].
fn parse_with_registry(state: &AppState, model_str: &str) -> crate::model::ParsedModel {
    state.parse_model(model_str)
}

/// Is this `provider/model` a zero-cost model?
///
/// The catalog verdict wins whenever it speaks: a `-free` id the catalog
/// charges for is paid, and a deprecated id is never free, whatever its
/// name says. The id's shape (`-free` suffix / `free` name) is only the
/// fallback for ids the catalog has no pricing verdict for — the same
/// authority order [`model_cost`] already uses, so the free chain and
/// cost-aware ordering can never disagree about a model.
pub fn is_free_model(state: &AppState, provider: &str, model: &str) -> bool {
    let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
    is_free_model_with(&merged_free, provider, model)
}

/// [`is_free_model`] against an already-fetched merged free set, for
/// loops that judge many models in one request (listing, the free
/// pool): the set is fetched once, not per model.
///
/// The free-catalog verdict is the *merged* one (baseline <- overlay
/// <- local), never the embedded baseline alone: a model an overlay
/// retired or the operator tombstoned is not free, however the
/// baseline lists it — and that withdrawal is authoritative, so the
/// `-free` name fallback cannot resurrect it. Conversely a free
/// model only the overlay/local layer knows counts. Free-catalog
/// listing is provider-specific truth: a model priced elsewhere can
/// still be free inside this provider's tier (Cloudflare/Gemini),
/// and a provider merely having a free tier never makes its paid
/// models free (OpenRouter claude/gpt).
pub fn is_free_model_with(
    merged_free: &std::collections::HashSet<(String, String)>,
    provider: &str,
    model: &str,
) -> bool {
    if crate::free_catalog::free_set_contains(merged_free, provider, model) {
        return true;
    }
    if crate::free_catalog::baseline_free_model(provider, model) {
        // Baseline-free but absent from the merged set: an overlay or
        // local layer withdrew the offer (retired, recategorised, or
        // tombstoned). The withdrawal binds.
        return false;
    }
    if crate::free_catalog::allocation_free_model(provider, model) {
        return true;
    }
    free_verdict(
        crate::model_catalog::lookup(provider, model).as_ref(),
        model,
    )
}

/// [`is_free_model`] against one already-resolved catalog row, split out so
/// the authority order is testable without installing a process-wide index.
fn free_verdict(entry: Option<&crate::model_catalog::CatalogEntry>, model: &str) -> bool {
    if let Some(entry) = entry {
        if entry.deprecated {
            return false;
        }
        if let Some(free) = entry.free() {
            return free;
        }
    }
    is_free_name(model)
}

/// List pricing for one `provider/model`, for cost-aware ordering.
///
/// Authority order: local inference (ollama/lmstudio/vllm) is explicit
/// zero whatever the same id costs elsewhere; then the models.dev catalog
/// row (exact provider first, then the model-first fallback) — a published
/// price that settles the free verdict, free or paid, beats the id's
/// shape, so a `-free` name the catalog charges for is priced, not free.
/// With no speaking catalog pricing, a `-free` id is explicit zero.
/// Anything else is unknown (`None`) and must score neutral.
pub fn model_cost(provider: &str, model: &str) -> Option<crate::model_catalog::ModelCost> {
    if matches!(provider, "ollama" | "lmstudio" | "vllm")
        || crate::free_catalog::allocation_free_model(provider, model)
    {
        return Some(crate::model_catalog::ModelCost::FREE);
    }
    let catalog = crate::model_catalog::lookup(provider, model).and_then(|entry| entry.cost);
    if let Some(cost) = catalog.filter(|cost| cost.free_verdict().is_some()) {
        return Some(cost);
    }
    if is_free_name(model) {
        return Some(crate::model_catalog::ModelCost::FREE);
    }
    catalog
}

/// A zero-cost model id by name: a `-free` suffix or the literal `free`.
pub fn is_free_name(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    lower == "free"
        || lower.ends_with("-free")
        || lower.ends_with(":free")
        || lower.ends_with("/free")
        || lower.starts_with("free-")
}

/// Order model ids best-first: widest context window, then reasoning support,
/// then name. Newness has no directory here, so this is the whole score.
pub fn rank_models(state: &AppState, provider: &str, models: Vec<String>) -> Vec<String> {
    let mut scored: Vec<(i64, bool, String)> = models
        .into_iter()
        .map(|model| {
            let caps = state.capabilities_for_model(provider, &model);
            (caps.context_window, caps.supports_reasoning, model)
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
    scored.into_iter().map(|(_, _, model)| model).collect()
}

/// Candidate pool for `auto/free`: every provider's zero-cost ids, best-first.
///
/// The whole pool is collected before ranking: capping per provider (or
/// returning as soon as the cap filled) let whichever provider sorted
/// first spend the entire chain on its own ids, so a wider-context free
/// model on a later provider never made the cut. Rank globally, then cap.
pub fn free_candidates(state: &AppState, combo_name: &str) -> Vec<Candidate> {
    let merged_free = crate::free_catalog::merged_free_set(&state.config.data_dir);
    let mut pool: Vec<(String, String)> = Vec::new();
    // One grouped connection scan for every keyed provider, not a
    // store rescan per provider plus one per model for the hidden
    // check the grouped lists already applied.
    let providers = state.providers_with_keys();
    let mut models_by_provider = state.models_for_providers(&providers);
    for provider in providers {
        for model in models_by_provider.remove(&provider).unwrap_or_default() {
            if is_free_model_with(&merged_free, &provider, &model) {
                pool.push((provider.clone(), model));
            }
        }
    }
    let ranked = rank_free_pool(pool, |provider, model| {
        let caps = state.capabilities_for_model(provider, model);
        (caps.context_window, caps.supports_reasoning)
    });
    ranked
        .into_iter()
        .enumerate()
        .map(|(position, (provider, model))| Candidate {
            provider,
            model,
            combo: Some(combo_name.to_string()),
            position,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        })
        .collect()
}

/// Dedupe, rank and cap the free pool: widest context first, then reasoning
/// support, then provider and model name so equal scores resolve stably.
/// The same id can reach the pool twice (configured model_list plus the
/// discovered directory); a duplicate is not a second chance at the same
/// model, it is the same attempt retried on the same account, so each
/// `(provider, model)` is taken once. The cap applies only after the
/// global ranking, never while collecting.
fn rank_free_pool(
    pool: Vec<(String, String)>,
    score: impl Fn(&str, &str) -> (i64, bool),
) -> Vec<(String, String)> {
    let mut seen: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
    let mut scored: Vec<(i64, bool, String, String)> = pool
        .into_iter()
        .filter(|pair| seen.insert(pair.clone()))
        .map(|(provider, model)| {
            let (context, reasoning) = score(&provider, &model);
            (context, reasoning, provider, model)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.cmp(&b.2))
            .then(a.3.cmp(&b.3))
    });
    scored.truncate(AUTO_FREE_MAX_CANDIDATES);
    scored
        .into_iter()
        .map(|(_, _, provider, model)| (provider, model))
        .collect()
}

/// Build the candidate list for an incoming model string.
/// Is `model_str` a combo name (dashboard-managed, config `[[combos]]`, or a
/// built-in `auto/*` router)? Model-access scoping checks combos separately
/// from concrete models, so the two allow lists stay independent.
pub fn is_combo_target(state: &AppState, model_str: &str) -> bool {
    // `combo/x` is a legacy alias for the combo `x` (candidates_for_combo strips
    // it too); without this a restricted key's model allow list could be
    // escalated into a combo grant, or an allowed combo refused.
    let name = model_str.strip_prefix("combo/").unwrap_or(model_str);
    if canonical_auto_name(name).is_some() {
        return true;
    }
    state
        .combos
        .list()
        .iter()
        .any(|c| c.enabled && c.name == name)
        || state.config.combos.iter().any(|c| c.name == name)
}

/// Stored strategy of the combo this request names, when it is not a
/// known (canonical or legacy) spelling. Dispatch must fail with an
/// explicit error naming it, never silently order as `priority`.
pub fn unknown_strategy_for(state: &AppState, model_str: &str) -> Option<String> {
    let requested = model_str.strip_prefix("combo/").unwrap_or(model_str);
    let strategy = state
        .combos
        .list()
        .into_iter()
        .find(|c| c.enabled && c.name == requested)
        .and_then(|c| c.strategy)
        .or_else(|| {
            state
                .config
                .combos
                .iter()
                .find(|c| c.name == requested)
                .and_then(|c| c.strategy.clone())
        })?;
    let trimmed = strategy.trim();
    (!trimmed.is_empty() && !is_known_strategy(trimmed)).then(|| trimmed.to_string())
}

pub fn resolve_candidates(state: &AppState, model_str: &str) -> Vec<Candidate> {
    resolve_candidates_with(state, model_str, None)
}

/// [`resolve_candidates`] with the incoming request's size, so `auto/*` routers
/// can choose models that actually fit it.
pub fn resolve_candidates_with(
    state: &AppState,
    model_str: &str,
    fit: Option<RequestFit>,
) -> Vec<Candidate> {
    resolve_candidates_with_features(state, model_str, fit, None)
}

/// [`resolve_candidates_with`] with the request's content signals, threaded
/// to any `decision` combo (including a nested one) in the chain.
pub fn resolve_candidates_with_features(
    state: &AppState,
    model_str: &str,
    fit: Option<RequestFit>,
    features: Option<&RequestFeatures>,
) -> Vec<Candidate> {
    resolve_candidates_with_affinity(state, model_str, fit, features, None)
}

pub fn resolve_candidates_with_affinity(
    state: &AppState,
    model_str: &str,
    fit: Option<RequestFit>,
    features: Option<&RequestFeatures>,
    affinity: Option<&OrderAffinity>,
) -> Vec<Candidate> {
    // Operator aliases rewrite the *routing* name, not just the parse:
    // alias -> combo and alias -> auto/* must resolve as if the caller had
    // typed the target, and alias -> provider/model is an explicit provider
    // request no combo may hijack.
    let aliased;
    let model_str = match state.model_aliases.resolve(model_str) {
        Some(target) => {
            aliased = target;
            aliased.as_str()
        }
        None => model_str,
    };
    let parsed = parse_with_registry(state, model_str);

    // Built-in auto/* models are virtual combos. The Rust build does not have
    // the original's scoring/radar service, so use the first effective model
    // from each usable provider as a deterministic candidate pool rather than
    // treating `auto` as an unknown provider.
    if let Some(canonical) = canonical_auto_name(model_str) {
        let candidates = auto_candidates(state, canonical, fit);
        if !candidates.is_empty() {
            return order_candidates(state, "priority", candidates);
        }
    }

    // 1) combos. A combo that *declares* the requested name owns the request:
    // it is tried before every other combo across both storages, and when none
    // of its mirrors fields a candidate the request fails rather than being
    // answered by a combo that merely declares the same model id. Storage order
    // must not decide which chain serves a request: the per-key allow list is
    // checked against the requested name, so any substituted chain bypasses
    // that check.
    //
    // A nameless shell (no providers, no models) is an unfinished combo, not a
    // claim on the name: it must not veto the bare-model resolution below.
    let requested = model_str.strip_prefix("combo/").unwrap_or(model_str);
    let is_named = |name: &str| name == requested;
    let managed: Vec<_> = state
        .combos
        .list()
        .into_iter()
        .filter(|c| c.enabled)
        .collect();
    let ordered = managed
        .iter()
        .map(|c| {
            (
                c.name.as_str(),
                c.strategy.as_deref(),
                &c.providers,
                &c.models,
                c.targets.as_slice(),
            )
        })
        .chain(state.config.combos.iter().map(|c| {
            (
                c.name.as_str(),
                c.strategy.as_deref(),
                &c.providers,
                &c.models,
                &[] as &[ComboTarget],
            )
        }));
    // Only a combo with at least one provider step can claim the request's
    // name: `candidates_for_combo` refuses provider-less combos outright, so a
    // models-only or empty combo can never field it — counting either as a
    // claim would let an unservable definition veto the bare-model resolution
    // below, and a models-only combo can never grow into serving one. Shells
    // stay in `rest`: they can neither veto the request nor outrank a healthy
    // mirror there.
    let (named, rest): (Vec<_>, Vec<_>) =
        ordered.partition(|(name, _, providers, _, _)| is_named(name) && !providers.is_empty());
    // One expansion context for every root this request tries:
    // named mirrors and bare-model claimants alike. A fresh budget
    // per root let N planted diamond roots burn N budgets (and N
    // store snapshots) on one request before a healthy root — or
    // the bare-provider fallback — was ever reached.
    let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS).with_fit(fit);
    if !named.is_empty() {
        for (name, strategy, providers, models, targets) in &named {
            // No root can field a candidate without a visit to
            // charge its first spec against.
            if ctx.visits_left == 0 {
                break;
            }
            if let Some(cands) = candidates_for_combo(
                state, name, *strategy, providers, models, targets, model_str, &parsed,
                features, affinity, &mut ctx,
            ) {
                return cands;
            }
        }
        // Every mirror of the named combo is out of service (roster drained or
        // every member hidden): fail the request instead of letting an
        // unrelated combo answer under a name the caller — and its allow
        // list — trust.
        tracing::warn!(
            combo = %requested,
            "named combo is defined but has no available members; failing the request instead of substituting another combo"
        );
        return Vec::new();
    }
    for (name, strategy, providers, models, targets) in rest {
        if ctx.visits_left == 0 {
            break;
        }
        if let Some(cands) = candidates_for_combo(
            state, name, strategy, providers, models, targets, model_str, &parsed, features,
            affinity, &mut ctx,
        ) {
            return cands;
        }
    }

    let mut out: Vec<Candidate> = Vec::new();

    // 2) explicit provider prefix
    if let Some(prov) = &parsed.provider {
        // An explicit `ollama/…` (or any local lane) is not an opt-in: the
        // caller naming loopback must not make the gateway dial it. Only an
        // enabled connection/credential for the lane does. Fail closed —
        // no same-format fallback substitution either.
        if !local_lane_opted_in(state, prov) {
            tracing::warn!(
                provider = %prov,
                "explicit local-lane request refused: no enabled connection/credential opts it in"
            );
            return Vec::new();
        }
        // A hidden model named directly is refused, not rerouted: the
        // operator disabled it on this provider, so the honest answer is
        // the caller's model-not-found, never a silent dispatch to another
        // provider that happens to advertise the same id.
        if state.model_is_hidden(prov, &parsed.model) {
            tracing::warn!(
                provider = %prov,
                model = %parsed.model,
                "explicit request for a hidden model refused instead of rerouting"
            );
            return Vec::new();
        }
        // Explicit provider means explicit: this provider is the whole
        // chain. No silent fallback to same-format providers (which might
        // not even advertise the model, and would spend another account's
        // quota for a request priced/named for this one); a failure here
        // surfaces as this provider's own error.
        out.push(Candidate {
            provider: prov.clone(),
            model: parsed.model.clone(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        });
        return out;
    }

    // 3) bare unknown model: every keyed provider advertising it (hidden
    // models excluded by the grouped lists, same as combo dispatch).
    // One grouped connection scan, not a store rescan per provider
    // plus a hidden-check rescan per advertising provider.
    let providers = state.providers_with_keys();
    let models_by_provider = state.models_for_providers(&providers);
    for id in providers {
        let advertises = models_by_provider
            .get(&id)
            .is_some_and(|models| models.iter().any(|m| m == &parsed.model));
        if advertises {
            out.push(Candidate {
                provider: id,
                model: parsed.model.clone(),
                combo: None,
                position: out.len(),
                weight: 1.0,
                order_locked: false,
                label: None,
                hidden: false,
                quota_only: false,
                decision_reason: None,
                pinned_connection_id: None,
                allowed_connection_ids: Vec::new(),
                expansion_truncated: false,
                promoted_over_blocked: false,
            });
        }
    }
    out
}

/// Runtime behaviour (retries / retry delay / failover-on-429) of the
/// named combo: dashboard-managed first, then `omniroute.toml`, else the
/// historical defaults (no retries, fail over on 429). The outermost
/// combo a request names owns these values; a nested combo's own values
/// do not apply while it is a step of another combo.
pub fn combo_runtime_config(state: &AppState, name: &str) -> ComboRuntimeConfig {
    let bare = name.strip_prefix("combo/").unwrap_or(name);
    if let Some(combo) = state.combos.list().into_iter().find(|c| c.name == bare) {
        return combo.runtime_config();
    }
    if let Some(combo) = state.config.combos.iter().find(|c| c.name == bare) {
        return combo.runtime_config();
    }
    ComboRuntimeConfig::default()
}

/// Resolve an *unsaved* combo definition (the editor's dry-run): the same
/// expansion and ordering a request naming it would get, without storing
/// anything and without advancing round-robin cursors or rolling the
/// random strategies (`PreviewGuard`), so previewing edits never changes
/// where the next real request starts.
pub fn resolve_unsaved_combo(state: &AppState, combo: &ManagedCombo) -> Vec<Candidate> {
    let _preview = PreviewGuard::enter();
    let name = combo.name.trim();
    let providers = if combo.targets.is_empty() {
        combo.providers.clone()
    } else {
        combo.member_specs()
    };
    if providers.is_empty() {
        return Vec::new();
    }
    let parsed = parse_with_registry(state, name);
    let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
    candidates_for_combo(
        state,
        name,
        combo.strategy.as_deref(),
        &providers,
        &combo.models,
        &combo.targets,
        name,
        &parsed,
        None,
        None,
        &mut ctx,
    )
    .unwrap_or_default()
}

/// Why one step of a combo would not serve right now (dry-run output).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComboSkipReason {
    /// 1-based step position in the combo definition, so duplicate
    /// targets stay distinguishable in dry-run output.
    pub step: usize,
    pub target: String,
    pub reason: String,
}

/// Why a resolved candidate would be skipped at dispatch right now, if it
/// would: circuit/cooldown, model ban or cooldown, a missing pinned
/// connection, or the quota-only reserve gate.
pub fn candidate_skip_reason(state: &AppState, candidate: &Candidate) -> Option<String> {
    candidate_truth(state, candidate).skip_reason()
}

/// Per-step skip reasons for a combo definition (saved or unsaved), so a
/// dry-run explains steps that never reach the candidate chain — disabled,
/// outside active hours, self-referencing, unknown, hidden — as well as
/// resolved steps a live gate would skip. Steps that would serve are
/// omitted.
pub fn combo_step_skip_reasons(
    state: &AppState,
    combo: &ManagedCombo,
    candidates: &[Candidate],
) -> Vec<ComboSkipReason> {
    let now = crate::router::schedule::now_unix();
    let mut out = Vec::new();
    // Structured steps when present; otherwise the legacy provider specs
    // as enabled, unscheduled steps.
    let steps: Vec<ComboTarget> = if combo.targets.is_empty() {
        combo
            .providers
            .iter()
            .map(|spec| ComboTarget {
                target: spec.clone(),
                enabled: true,
                ..Default::default()
            })
            .collect()
    } else {
        combo.targets.clone()
    };
    // Known nested-combo names, snapshotted once: the unknown-step
    // verdict only needs existence (enabled managed, or config —
    // the same set nested expansion can resolve), but looking it up
    // per step cloned the whole managed store per step, so a dry-run
    // of a 1024-step combo paid 1024 store clones. Provider-token
    // resolution is memoised per token for the same reason, as in
    // expansion: its dynamic fallback scans known provider ids.
    let known_combos: std::collections::HashSet<String> = state
        .combos
        .list()
        .into_iter()
        .filter(|c| c.enabled)
        .map(|c| c.name)
        .chain(state.config.combos.iter().map(|c| c.name.clone()))
        .collect();
    let mut resolved_tokens: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for (step_index, step) in steps.iter().enumerate() {
        let spec = step.target.trim();
        if spec.is_empty() {
            continue;
        }
        let mut reasons: Vec<String> = Vec::new();
        if !step.enabled {
            reasons.push("step disabled".to_string());
        }
        if let Some(schedule) = &step.schedule {
            if !schedule.is_active_at(now) {
                reasons.push("outside its active hours".to_string());
            }
        }
        let bare = spec
            .rsplit_once('=')
            .map(|(head, _)| head)
            .filter(|head| !head.is_empty())
            .unwrap_or(spec);
        let nested_name = bare.strip_prefix("combo/").unwrap_or(bare);
        if nested_name == combo.name.trim() {
            reasons.push("self-reference (skipped at dispatch)".to_string());
        }
        let (provider, model, _) = parse_provider_spec(spec);
        let resolved_provider = resolved_tokens
            .entry(provider.clone())
            .or_insert_with(|| state.resolve_provider_token(&provider))
            .clone();
        let is_leaf = state.registry.contains(&provider)
            || state.registry.contains(&resolved_provider);
        if !is_leaf
            && !AUTO_COMBO_NAMES.contains(&bare)
            && !known_combos.contains(nested_name)
            && nested_name != combo.name.trim()
        {
            reasons.push("unknown provider or combo".to_string());
        }
        if is_leaf {
            if let Some(model) = &model {
                let provider = resolved_provider;
                if state.model_is_hidden(&provider, model) {
                    reasons.push("model hidden".to_string());
                }
            }
        }
        if reasons.is_empty() {
            // The step resolves; report a live gate on its candidate(s).
            // A nested/auto step expands to several candidates: it is only
            // skipped when every expanded candidate is gated.
            let expanded: Vec<&Candidate> = candidates
                .iter()
                .filter(|c| {
                    format!("{}/{}", c.provider, c.model) == bare
                        || (!is_leaf && c.combo.as_deref() == Some(combo.name.trim()))
                })
                .collect();
            if is_leaf {
                // Duplicate targets resolve to several candidates that
                // differ only in step metadata; judge this step by the
                // candidate carrying its own pin/subset/label, not the
                // first duplicate in the chain.
                let candidate = expanded
                    .iter()
                    .find(|c| {
                        c.pinned_connection_id == step.connection_id
                            && c.allowed_connection_ids == step.allowed_connection_ids
                            && c.label == step.label
                            && c.quota_only == step.fallback_only_on_quota_exhaustion
                    })
                    .or_else(|| expanded.first());
                if let Some(candidate) = candidate {
                    if let Some(reason) = candidate_skip_reason(state, candidate) {
                        reasons.push(reason);
                    }
                }
            } else if !expanded.is_empty()
                && expanded
                    .iter()
                    .all(|c| candidate_skip_reason(state, c).is_some())
            {
                reasons.push("every expanded candidate is currently gated".to_string());
            }
        }
        if !reasons.is_empty() {
            out.push(ComboSkipReason {
                step: step_index + 1,
                target: spec.to_string(),
                reason: reasons.join("; "),
            });
        }
    }
    out
}

#[cfg(test)]
mod load_order_tests {
    use super::*;

    fn cand(provider: &str) -> Candidate {
        Candidate {
            provider: provider.to_string(),
            model: "m".to_string(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        }
    }

    /// D3: the load-based strategies must send load *away* from a busy
    /// provider — a `Reverse` put the busiest candidate at the head.
    #[test]
    fn least_used_prefers_the_lightest_candidate() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        // Give p0 a load the others do not have.
        let _guard_p0: Vec<_> = (0..5)
            .map(|_| state.circuits.begin_request_guard_for_model("p0", "m"))
            .collect();
        state.circuits.begin_request("p1");
        let out = order_candidates(
            &state,
            "least-used",
            vec![cand("p0"), cand("p1"), cand("p2")],
        );
        let head = out[0].provider.clone();
        assert_ne!(head, "p0", "the busiest provider must not lead the chain");
        assert!(
            head == "p1" || head == "p2",
            "an idle or light provider must lead, got {head}"
        );
    }

    #[test]
    fn least_used_tells_same_provider_models_apart() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        let _busy: Vec<_> = (0..5)
            .map(|_| state.circuits.begin_request_guard_for_model("p0", "slow"))
            .collect();
        let mut slow = cand("p0");
        slow.model = "slow".into();
        let mut fast = cand("p0");
        fast.model = "fast".into();
        for _ in 0..4 {
            let out = order_candidates(&state, "least-used", vec![slow.clone(), fast.clone()]);
            assert_eq!(out[0].model, "fast", "same-provider pile-on: {out:?}");
        }
    }

    #[test]
    fn smart_exploration_gives_runner_up_a_share() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        let mut heads = std::collections::HashMap::new();
        for _ in 0..32 {
            let out = order_candidates(&state, "smart", vec![cand("explore-a"), cand("explore-b")]);
            *heads.entry(out[0].provider.clone()).or_insert(0usize) += 1;
            // Dispatch completes: the ordering reservation converts to
            // in-flight and releases, so load ties again next request.
            // Without this, anti-herding reservations alternate heads.
            drop(
                state
                    .circuits
                    .begin_request_guard_for_model(&out[0].provider, &out[0].model),
            );
        }
        let b = heads.get("explore-b").copied().unwrap_or(0);
        assert!(b >= 2, "runner-up never explored: {heads:?}");
        assert!(b <= 8, "exploration swamped the greedy head: {heads:?}");
    }

    #[test]
    fn smart_exploration_reaches_candidate_c() {
        let state = AppState::for_tests(Vec::new(), None);
        // A/B recently successful (smart heads), C never: explore must
        // rotate to C, not only swap the runner-up forever.
        state.circuits.record_success("explore-a");
        state.circuits.record_success("explore-b");
        let mut heads = std::collections::HashMap::new();
        for _ in 0..64 {
            let out = order_candidates(
                &state,
                "smart",
                vec![cand("explore-a"), cand("explore-b"), cand("explore-c")],
            );
            *heads.entry(out[0].provider.clone()).or_insert(0usize) += 1;
        }
        assert!(
            heads.get("explore-c").copied().unwrap_or(0) >= 1,
            "candidate C exiled forever: {heads:?}"
        );
    }

    #[test]
    fn lkgp_prefers_the_most_recent_success() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        // Ordering judges dispatchable lanes only (one lane truth):
        // unknown providers have no lane, so their last-used reads 0
        // however recent the recorded success. Seed real accounts.
        // The unique model also keys a fresh exploration cursor, so
        // the 1-in-8 explore swap cannot flake this single draw.
        for (provider, connection) in [
            ("openai", "lkgp-a"),
            ("groq", "lkgp-b"),
            ("anthropic", "lkgp-c"),
        ] {
            state.refresh_account_pool(
                provider,
                vec![crate::state::AccountCredential {
                    free_lane_account: false,
                    connection_id: connection.into(),
                    name: connection.into(),
                    api_key: Some(format!("k-{connection}")),
                    base_url: None,
                    api_type: None,
                    force_responses_upstream: None,
                    chat_path: None,
                    proxy_url: None,
                }],
            );
        }
        // Last-used truth is per provider+model+account (ratelimit),
        // recorded on dispatch success alongside the circuit verdict.
        state.ratelimit.record_success(
            "anthropic",
            "lkgp-m",
            "lkgp-c",
            10,
            None,
            crate::router::quota::now_ms(),
        );
        let candidate = |provider: &str| {
            let mut candidate = cand(provider);
            candidate.model = "lkgp-m".into();
            candidate
        };
        let out = order_candidates(
            &state,
            "lkgp",
            vec![
                candidate("openai"),
                candidate("groq"),
                candidate("anthropic"),
            ],
        );
        assert_eq!(
            out[0].provider, "anthropic",
            "the most recent success must lead the chain"
        );
    }

    #[test]
    fn p2c_moves_the_lighter_choice_to_the_front() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        let _busy: Vec<_> = (0..8)
            .map(|_| state.circuits.begin_request_guard_for_model("p0", "m"))
            .collect();
        let mut heads = std::collections::HashMap::new();
        for _ in 0..40 {
            let out = order_candidates(&state, "p2c", vec![cand("p0"), cand("p1"), cand("p2")]);
            *heads.entry(out[0].provider.clone()).or_insert(0usize) += 1;
        }
        let busiest = heads.get("p0").copied().unwrap_or(0);
        let others: usize = heads
            .iter()
            .filter(|(k, _)| *k != "p0")
            .map(|(_, v)| *v)
            .sum();
        println!("D3/p2c heads={heads:?}");
        assert!(
            others > busiest,
            "the busiest provider must not lead the chain: {heads:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_tier_known_beats_unknown_and_low_loses() {
        let now = 1_000_000u64;
        let truth = |remaining, limit, reset| {
            Some(crate::router::ratelimit::QuotaTruth {
                remaining,
                limit,
                fraction: remaining as f64 / limit as f64,
                reset_at_ms: reset,
                cooling_ms: 0,
            })
        };
        assert!(quota_tier(truth(3, 5, Some(now + 3_000)), now) < quota_tier(None, now));
        assert!(quota_tier(None, now) < quota_tier(truth(1, 100, Some(now + 60_000)), now));
        assert!(quota_tier(truth(1, 100, Some(now + 5_000)), now) < quota_tier(None, now));
        assert!(quota_tier(None, now) < quota_tier(truth(0, 5, Some(now + 60_000)), now));
        for legacy in [
            "quota-weighted",
            "quota-share",
            "reset-aware",
            "reset-window",
            "weekly-reset",
            "reset-window-order",
            "cache-optimized",
            "decision",
        ] {
            assert_eq!(try_normalize_strategy(legacy), Some("smart"), "{legacy}");
        }
    }

    #[test]
    fn quota_only_reserve_order_is_stable_partition_for_every_mask() {
        // Reserve declared anywhere must be revisited after every
        // normal candidate in the same request (it unlocks only
        // when a normal exhausts quota); normals keep order,
        // reserves keep order, nothing drops or duplicates.
        for mask in 0u32..256 {
            let flags: Vec<bool> = (0..8).map(|i| mask & (1 << i) != 0).collect();
            let order = quota_only_last_order(&flags);
            let mut sorted = order.clone();
            sorted.sort_unstable();
            assert_eq!(sorted, (0..8).collect::<Vec<_>>(), "mask {mask:b}");
            let expected: Vec<usize> = (0..8).filter(|i| !flags[*i])
                .chain((0..8).filter(|i| flags[*i])).collect();
            assert_eq!(order, expected, "mask {mask:b}");
        }
    }

    #[test]
    fn block5_quota_verdict_scans_every_lane_component_not_earliest_binding() {
        // Generated lane pairs: a saturated/rate-queue lane freeing
        // in 0 beside a quota lane, or a circuit component binding
        // over a quota component, must still surface the quota
        // verdict (reserve unlock + terminal 429 attribution).
        let lane = |components: Vec<LaneComponent>| LaneTruth {
            lane: CandidateLane {
                connection_id: None,
                account_label: None,
                quota_key: "k".into(),
                circuit_key: "k".into(),
                free_bucket: None,
            },
            components,
        };
        let comp = |wait, reason, class| LaneComponent::new(wait, reason, "account", class, 1);
        for mask_reason in ["saturated", "free-lane-saturated", "rate-queue", "circuit-cooldown"] {
            for quota_reason in ["quota-exhausted", "free-lane-budget", "subscription-quota"] {
                let truth = CandidateTruth {
                    id: "x".into(), provider: "p".into(), model: "m".into(),
                    quota_only: false, no_lane_reason: None, warm_probe_possible: false,
                    lanes: vec![
                        lane(vec![comp(0, mask_reason, LaneBlockClass::Queueable)]),
                        lane(vec![
                            comp(90_000, "circuit-cooldown", LaneBlockClass::Soft),
                            comp(30_000, quota_reason, LaneBlockClass::Hard),
                        ]),
                    ],
                };
                let verdict = truth.quota_verdict().expect("quota verdict surfaces");
                assert_eq!(verdict.1, quota_reason, "{mask_reason}/{quota_reason}");
                assert_eq!(verdict.0, 30_000);
                let skip = truth.skip_reason().expect("skip reason");
                assert!(
                    skip.contains("quota") || skip.contains("budget exhausted"),
                    "{mask_reason}/{quota_reason}: {skip}"
                );
            }
        }
        // Unknown-reset subscription quota unlocks alone, but a
        // known sibling reset is the promiseable verdict.
        for (components, expected) in [
            (vec![comp(0, "subscription-quota", LaneBlockClass::Hard)], (0, "subscription-quota")),
            (
                vec![
                    comp(0, "subscription-quota", LaneBlockClass::Hard),
                    comp(30_000, "quota-exhausted", LaneBlockClass::Hard),
                ],
                (30_000, "quota-exhausted"),
            ),
        ] {
            let truth = CandidateTruth {
                id: "x".into(), provider: "p".into(), model: "m".into(),
                quota_only: false, no_lane_reason: None, warm_probe_possible: false,
                lanes: vec![lane(components)],
            };
            let verdict = truth.quota_verdict().expect("quota verdict surfaces");
            assert_eq!((verdict.0, verdict.1), expected);
        }
        // No quota component anywhere: no verdict invented.
        let truth = CandidateTruth {
            id: "x".into(), provider: "p".into(), model: "m".into(),
            quota_only: false, no_lane_reason: None, warm_probe_possible: false,
            lanes: vec![lane(vec![comp(0, "saturated", LaneBlockClass::Queueable)])],
        };
        assert!(truth.quota_verdict().is_none());
    }

    #[test]
    fn nested_smart_combo_counts_affinity_selection_once() {
        // Outer smart combo containing a nested smart combo:
        // affinity pin/stats are the outermost combo's, once per
        // request — nested ordering must not double-count.
        let mut state = AppState::for_tests(Vec::new(), None);
        for provider in ["openai", "groq", "anthropic"] {
            state.config.credentials.insert(
                provider.into(),
                crate::config::ProviderCredentials {
                    api_key: Some(format!("k-{provider}")),
                    model_list: vec!["m".into()],
                    ..Default::default()
                },
            );
        }
        for (name, providers) in [
            ("inner-smart", vec!["openai/m", "groq/m"]),
            ("outer-smart", vec!["inner-smart", "anthropic/m"]),
        ] {
            state.config.combos.push(ComboConfig {
                name: name.into(),
                strategy: Some("smart".into()),
                providers: providers.into_iter().map(str::to_string).collect(),
                ..Default::default()
            });
        }
        let affinity = OrderAffinity {
            key: crate::router::selection::AffinityKey("conv".into()),
            est_prefix_tokens: 100_000,
        };
        let cands = resolve_candidates_with_affinity(
            &state, "outer-smart", None, None, Some(&affinity),
        );
        assert_eq!(cands.len(), 3, "{cands:?}");
        let snap = state.selection.snapshot_json(
            &crate::router::selection::SelectionConfig::default(),
            crate::router::quota::now_ms(),
        );
        assert_eq!(snap["comboSelections"], 1, "{snap}");
    }

    #[test]
    fn block5_nested_smart_affinity_pin_heads_the_pinned_candidate() {
        // Matrix: pin inside a nested block beside a sibling, and
        // pin inside the only (nested) block. Moving only the
        // group left the block's head dispatching first.
        for outer_providers in [vec!["inner-smart", "anthropic/m"], vec!["inner-smart"]] {
            let mut state = AppState::for_tests(Vec::new(), None);
            for provider in ["openai", "groq", "anthropic"] {
                state.config.credentials.insert(
                    provider.into(),
                    crate::config::ProviderCredentials {
                        api_key: Some("k".into()),
                        model_list: vec!["m".into()],
                        ..Default::default()
                    },
                );
            }
            for (name, providers) in [
                ("inner-smart", vec!["openai/m", "groq/m"]),
                ("outer-smart", outer_providers.clone()),
            ] {
                state.config.combos.push(ComboConfig {
                    name: name.into(),
                    strategy: Some("smart".into()),
                    providers: providers.into_iter().map(str::to_string).collect(),
                    ..Default::default()
                });
            }
            let key = crate::router::selection::AffinityKey("conv".into());
            state.selection.record_served(
                &crate::router::selection::SelectionConfig::default(),
                "groq", "m", &key, "groq", 100_000, 0,
                crate::router::quota::now_ms(),
            );
            let affinity = OrderAffinity { key, est_prefix_tokens: 100_000 };
            let cands = resolve_candidates_with_affinity(
                &state, "outer-smart", None, None, Some(&affinity),
            );
            assert_eq!(
                cands.first().map(|c| c.provider.as_str()),
                Some("groq"),
                "outer {outer_providers:?}: {cands:?}"
            );
        }
    }

    #[test]
    fn attempt_budget_caps_every_dispatch_and_counts_exactly() {
        let budget = AttemptBudget::with_limit(3);
        let sibling = budget.clone();
        assert!(budget.try_take());
        assert!(sibling.try_take(), "clones share one counter");
        assert!(!budget.exhausted());
        assert!(sibling.try_take());
        assert!(budget.exhausted());
        assert!(!budget.try_take(), "the cap is hard, not advisory");
        assert_eq!(budget.used(), 3, "used is the exact dispatch count");
        assert_eq!(AttemptBudget::new().used(), 0);
    }
    use crate::config::ComboConfig;
    use crate::state::AppState;

    /// A free lane the test owns outright.
    ///
    /// The process-wide OpenCode roster that used to back `auto/free` and
    /// `auto/best-free` was deleted with the free-lane subsystem, so a bare
    /// `AppState::for_tests` has no zero-cost models at all and every roster
    /// assertion would read an empty chain. Each test declares the free
    /// models it expects to see, which also keeps them from depending on
    /// whatever credentials the host happens to export.
    fn state_with_free_lane(free: &[&str], paid: &[&str]) -> AppState {
        // `free_candidates` ranks the *discovered* roster, so a helper that only
        // injects config credentials leaves the test reading whatever roster a
        // sibling test installed. Callers hold `opencode_free::test_lock()`.
        crate::opencode_free::install_live(free.iter().map(|m| m.to_string()).collect());
        let mut state = AppState::for_tests(Vec::new(), None);
        state.config.credentials.insert(
            "openrouter".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                model_list: free
                    .iter()
                    .chain(paid.iter())
                    .map(|m| m.to_string())
                    .collect(),
                ..Default::default()
            },
        );
        state
    }

    /// The upstream free-roster contract, pinned without depending on roster
    /// contents: `auto/best-free` is the discovered roster plus configured
    /// zero-cost models, deduped on `(provider, model)` and ranked by
    /// context window. So every candidate is zero-cost, no paid id ever
    /// appears, the ids a test injected are all present, and no
    /// `(provider, model)` pair repeats. The roster itself may grow or
    /// re-rank; none of that may break these invariants.
    fn assert_free_chain_contract(candidates: &[Candidate], injected: &[&str], paid: &[&str]) {
        assert!(!candidates.is_empty(), "the free chain resolved to nothing");
        let mut seen = std::collections::BTreeSet::new();
        let merged_free =
            crate::free_catalog::merged_free_set(std::path::Path::new("/nonexistent"));
        for candidate in candidates {
            assert!(
                is_free_model_with(&merged_free, &candidate.provider, &candidate.model),
                "{}/{} is not zero-cost but sits in the free chain",
                candidate.provider,
                candidate.model
            );
            assert!(
                seen.insert((candidate.provider.clone(), candidate.model.clone())),
                "{}/{} appears twice in the free chain",
                candidate.provider,
                candidate.model
            );
            assert!(
                !paid.contains(&candidate.model.as_str()),
                "paid model {} must never spend from the free chain",
                candidate.model
            );
        }
        for model in injected {
            assert!(
                candidates.iter().any(|c| c.model == *model),
                "injected free model {model} missing from the chain: {:?}",
                candidates
                    .iter()
                    .map(|c| format!("{}/{}", c.provider, c.model))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn strategy_aliases_normalize() {
        assert_eq!(normalize_strategy("failover"), "priority");
        assert_eq!(normalize_strategy("usage"), "least-used");
        assert_eq!(normalize_strategy("rr"), "round-robin");
        assert_eq!(normalize_strategy("lkgp"), "lkgp");
        // TS-parity names: cache/quota/reset scoring is `smart` here,
        // context is its own canonical strategy.
        assert_eq!(normalize_strategy("cache-optimized"), "smart");
        assert_eq!(normalize_strategy("quota-weighted"), "smart");
        assert_eq!(normalize_strategy("reset-aware"), "smart");
        assert_eq!(normalize_strategy("reset-window"), "smart");
        assert_eq!(normalize_strategy("weekly-reset"), "smart");
        assert_eq!(normalize_strategy("context-optimized"), "context-optimized");
        assert_eq!(normalize_strategy("context"), "context-optimized");
        assert_eq!(normalize_strategy(" Cache-Optimized "), "smart");
    }

    #[test]
    fn deterministic_label_follows_strategy_aliases() {
        for s in [
            "priority",
            "failover",
            "round-robin",
            "rr",
            "roundrobin",
            " RR ",
            "fill-first",
            "auto",
        ] {
            assert!(is_deterministic_strategy(s), "{s}");
        }
        for s in [
            "smart",
            "cache-optimized",
            "quota-weighted",
            "reset-aware",
            "usage",
            "least-used",
            "context",
            "cost",
            "random",
            "decision",
            "weighted",
        ] {
            assert!(!is_deterministic_strategy(s), "{s}");
        }
    }

    #[test]
    fn unknown_strategy_is_rejected_on_write_but_falls_back_when_stored() {
        // Write path: strict, so a typo is a 400 instead of silent priority.
        assert_eq!(try_normalize_strategy("bogus"), None);
        assert_eq!(try_normalize_strategy("fusion"), None);
        assert!(!is_known_strategy("bogus"));
        assert!(is_known_strategy("cache-optimized"));
        // Stored-config path: never break boot, fall back to priority.
        assert_eq!(normalize_strategy("bogus"), "priority");
    }

    fn decision_profile_for_test() -> DecisionProfile {
        DecisionProfile {
            context_window: 128_000,
            max_output_tokens: 8_192,
            supports_vision: false,
            supports_pdf: false,
            supports_reasoning: false,
            cost: None,
            quality: None,
            load: 0,
            coding_name: false,
            small_tier: false,
        }
    }

    #[test]
    fn decision_collapsed_to_smart_and_fusion_stays_rejected() {
        // Pedro collapse: decision/quota-*/fill-first/auto are legacy
        // spellings migrating to what they actually did; writes must
        // use the canonical name and get an explicit migration error.
        assert_eq!(try_normalize_strategy("decision"), Some("smart"));
        assert_eq!(try_normalize_strategy(" Decision "), Some("smart"));
        assert!(is_known_strategy("decision"));
        assert!(!is_canonical_strategy("decision"));
        assert!(strategy_write_error("decision").unwrap().contains("smart"));
        assert!(strategy_write_error("quota-share")
            .unwrap()
            .contains("smart"));
        assert!(strategy_write_error("fill-first")
            .unwrap()
            .contains("priority"));
        assert!(strategy_write_error("smart").is_none());
        assert!(strategy_write_error("bogus")
            .unwrap()
            .contains("unknown strategy"));
        assert_eq!(canonical_auto_name("auto/best-fast"), Some("auto/best"));
        assert_eq!(canonical_auto_name("auto/claude-opus"), Some("auto/best"));
        assert_eq!(canonical_auto_name("auto/best-free"), Some("auto/free"));
        assert_eq!(canonical_auto_name("auto/best"), Some("auto/best"));
        assert_eq!(canonical_auto_name("auto/nope"), None);
        // The fan-out strategies remain unknown on write: accepting them
        // would silently approximate a multi-call dispatch.
        assert_eq!(try_normalize_strategy("fusion"), None);
        assert_eq!(try_normalize_strategy("pipeline"), None);
    }

    #[test]
    fn decision_score_prefers_coding_models_for_code() {
        let features = RequestFeatures {
            code: true,
            ..Default::default()
        };
        let generic = decision_score(&features, &decision_profile_for_test());
        let coding = decision_score(
            &features,
            &DecisionProfile {
                coding_name: true,
                supports_reasoning: true,
                ..decision_profile_for_test()
            },
        );
        assert!(coding.score > generic.score, "{coding:?} vs {generic:?}");
        assert!(coding.reasons.contains(&"code"));
        assert!(coding_model_name("qwen3-coder-480b"));
        assert!(coding_model_name("gpt-5-codex"));
        assert!(!coding_model_name("gpt-4o"));
        assert!(!coding_model_name("decoder-llm"));
    }

    #[test]
    fn decision_score_vision_and_context_are_hard_filters_not_drops() {
        let vision = RequestFeatures {
            needs_vision: true,
            ..Default::default()
        };
        // Even a free model cannot serve an image it cannot see.
        let free_blind = decision_score(
            &vision,
            &DecisionProfile {
                cost: Some(crate::model_catalog::ModelCost::FREE),
                ..decision_profile_for_test()
            },
        );
        let paid_sighted = decision_score(
            &vision,
            &DecisionProfile {
                supports_vision: true,
                cost: Some(crate::model_catalog::ModelCost::priced(
                    3.0,
                    15.0,
                    Some(0.3),
                )),
                ..decision_profile_for_test()
            },
        );
        assert!(!free_blind.eligible);
        assert!(paid_sighted.eligible);
        assert!(paid_sighted.reasons.contains(&"vision"));

        let long = RequestFeatures {
            prompt_tokens: 200_000,
            output_tokens: 4_096,
            ..Default::default()
        };
        let small_window = decision_score(&long, &decision_profile_for_test());
        let roomy = decision_score(
            &long,
            &DecisionProfile {
                context_window: 1_000_000,
                ..decision_profile_for_test()
            },
        );
        assert!(!small_window.eligible);
        assert!(small_window.reasons.contains(&"context-too-small"));
        assert!(roomy.eligible && roomy.reasons.contains(&"long-context"));
        // An unknown window is missing data, never a filter.
        let unknown = decision_score(
            &long,
            &DecisionProfile {
                context_window: 0,
                ..decision_profile_for_test()
            },
        );
        assert!(unknown.eligible);
    }

    #[test]
    fn decision_score_tools_reasoning_and_free_preference() {
        let tools = RequestFeatures {
            has_tools: true,
            ..Default::default()
        };
        let capable = decision_score(
            &tools,
            &DecisionProfile {
                supports_reasoning: true,
                ..decision_profile_for_test()
            },
        );
        let small = decision_score(
            &tools,
            &DecisionProfile {
                context_window: 32_000,
                small_tier: true,
                ..decision_profile_for_test()
            },
        );
        assert!(capable.score > small.score, "{capable:?} vs {small:?}");
        assert!(capable.reasons.contains(&"tools"));

        let reasoning = RequestFeatures {
            reasoning: true,
            ..Default::default()
        };
        let thinker = decision_score(
            &reasoning,
            &DecisionProfile {
                supports_reasoning: true,
                ..decision_profile_for_test()
            },
        );
        let plain = decision_score(&reasoning, &decision_profile_for_test());
        assert!(thinker.score > plain.score);
        assert!(thinker.reasons.contains(&"reasoning"));

        // Cost-sensitive default: with equal capability the free model wins
        // by a wide margin, and load still pushes away from a busy lane.
        let free = decision_score(
            &tools,
            &DecisionProfile {
                cost: Some(crate::model_catalog::ModelCost::FREE),
                supports_reasoning: true,
                ..decision_profile_for_test()
            },
        );
        assert!(free.score > capable.score + 30, "{free:?} vs {capable:?}");
        assert!(free.reasons.contains(&"free"));
        let busy_free = decision_score(
            &tools,
            &DecisionProfile {
                cost: Some(crate::model_catalog::ModelCost::FREE),
                supports_reasoning: true,
                load: 6,
                ..decision_profile_for_test()
            },
        );
        assert!(busy_free.score < free.score);
    }

    #[test]
    fn decision_cost_term_is_log_scale_free_dominant_and_unknown_neutral() {
        use crate::model_catalog::ModelCost;
        let priced = |input: f64, output: f64| Some(ModelCost::priced(input, output, None));
        let score = |cost: Option<ModelCost>| decision_cost_score(cost.as_ref());

        // Free dominates: +50, far clear of even a near-free paid bonus.
        assert_eq!(score(Some(ModelCost::FREE)), (50, Some("free")));
        let near_free = score(priced(0.001, 0.001)).0;
        assert!(
            near_free <= 15 && 50 - near_free >= 35,
            "near-free paid: {near_free}"
        );

        // Unknown is exactly neutral — no data, no reward, no punishment —
        // and so is known-paid without amounts (legacy/partial pricing).
        assert_eq!(score(None), (0, None));
        assert_eq!(score(Some(ModelCost::default())), (0, None));

        // Log scale around the $0.50/1M blended neutral point: each 10x
        // step moves the term by the same 12 points, cheap earns a bonus,
        // pricey is pushed back, and the clamp bounds both ends.
        assert_eq!(score(priced(0.05, 0.05)), (12, Some("cheap")));
        assert_eq!(score(priced(0.5, 0.5)).0, 0);
        assert_eq!(score(priced(5.0, 5.0)), (-12, Some("pricey")));
        assert_eq!(score(priced(50.0, 50.0)).0, -24);
        assert_eq!(
            score(priced(10_000.0, 10_000.0)).0,
            -40,
            "penalty is clamped"
        );
        // Monotonic in price, and the 75/25 blend weights input heavier:
        // swapping input/output prices moves the term.
        assert!(score(priced(1.0, 1.0)).0 > score(priced(2.0, 2.0)).0);
        assert!(score(priced(4.0, 0.0)).0 < score(priced(0.0, 4.0)).0);

        // Cache-aware: identical list prices, the model with cheap cache
        // reads scores better on input-heavy traffic.
        let no_cache = score(priced(3.0, 15.0)).0;
        let cheap_cache = score(Some(ModelCost::priced(3.0, 15.0, Some(0.3)))).0;
        assert!(cheap_cache > no_cache, "{cheap_cache} vs {no_cache}");

        // End to end through decision_score: with equal capability, free
        // beats cheap beats unknown beats pricey.
        let features = RequestFeatures {
            code: true,
            ..Default::default()
        };
        let verdict = |cost: Option<ModelCost>| {
            decision_score(
                &features,
                &DecisionProfile {
                    cost,
                    ..decision_profile_for_test()
                },
            )
            .score
        };
        assert!(verdict(Some(ModelCost::FREE)) > verdict(priced(0.05, 0.05)));
        assert!(verdict(priced(0.05, 0.05)) > verdict(None));
        assert!(verdict(None) > verdict(priced(5.0, 5.0)));
    }

    #[test]
    fn decision_quality_term_orders_matched_and_unmatched_is_neutral() {
        use crate::aa_quality::AaQuality;
        let quality = |intelligence: f64, coding: f64, agentic: f64| {
            Some(AaQuality {
                intelligence: Some(intelligence),
                coding: Some(coding),
                agentic: Some(agentic),
            })
        };
        let verdict = |features: &RequestFeatures, quality: Option<AaQuality>| {
            decision_score(
                features,
                &DecisionProfile {
                    quality,
                    ..decision_profile_for_test()
                },
            )
        };

        // General request: intelligence index orders, reason recorded.
        let general = RequestFeatures {
            reasoning: true,
            ..Default::default()
        };
        let strong = verdict(&general, quality(55.0, 30.0, 30.0));
        let weak = verdict(&general, quality(15.0, 90.0, 90.0));
        assert!(strong.score > weak.score, "{strong:?} vs {weak:?}");
        assert!(strong.reasons.contains(&"aa-quality"));
        assert!(weak.reasons.contains(&"aa-quality-low"));

        // Code request reads the coding index, not intelligence: the
        // coding-strong model wins despite weaker general intelligence.
        let code = RequestFeatures {
            code: true,
            ..Default::default()
        };
        let coder = verdict(&code, quality(30.0, 65.0, 30.0));
        let generalist = verdict(&code, quality(60.0, 35.0, 30.0));
        assert!(
            coder.score > generalist.score,
            "{coder:?} vs {generalist:?}"
        );

        // Tool request reads the agentic index.
        let tools = RequestFeatures {
            has_tools: true,
            ..Default::default()
        };
        let agent = verdict(&tools, quality(30.0, 30.0, 60.0));
        let talker = verdict(&tools, quality(60.0, 60.0, 25.0));
        assert!(agent.score > talker.score, "{agent:?} vs {talker:?}");

        // Unmatched is exactly the no-quality verdict: neutral, no token,
        // and a matched weak model ranks below it (measured weakness is
        // information; absence of data is not).
        let unmatched = verdict(&general, None);
        assert_eq!(
            unmatched.score,
            verdict(&general, Some(AaQuality::default())).score
        );
        assert!(!unmatched
            .reasons
            .iter()
            .any(|reason| reason.starts_with("aa-")));
        assert!(weak.score < unmatched.score && unmatched.score < strong.score);

        // Quality never outranks free on its own: the +50 free term stays
        // clear of the +30 quality clamp.
        let free_weak = decision_score(
            &general,
            &DecisionProfile {
                cost: Some(crate::model_catalog::ModelCost::FREE),
                quality: quality(15.0, 15.0, 15.0),
                ..decision_profile_for_test()
            },
        );
        let paid_strong = decision_score(
            &general,
            &DecisionProfile {
                cost: Some(crate::model_catalog::ModelCost::priced(0.5, 0.5, None)),
                quality: quality(70.0, 70.0, 70.0),
                ..decision_profile_for_test()
            },
        );
        assert!(
            free_weak.score > paid_strong.score,
            "{free_weak:?} vs {paid_strong:?}"
        );
    }

    #[test]
    fn model_cost_resolution_local_and_free_name_are_zero_unknown_is_none() {
        use crate::model_catalog::ModelCost;
        // The built-in snapshot carries no pricing, so these exercise the
        // non-catalog legs: local inference and `-free` ids are explicit
        // zero (even for an id that is paid elsewhere), everything else is
        // unknown rather than guessed.
        assert_eq!(model_cost("ollama", "gpt-5"), Some(ModelCost::FREE));
        assert_eq!(model_cost("lmstudio", "anything"), Some(ModelCost::FREE));
        assert_eq!(
            model_cost("openrouter", "some-model-free"),
            Some(ModelCost::FREE)
        );
        assert_eq!(model_cost("openai", "gpt-5"), None);
        assert_eq!(model_cost("no-such-provider", "no-such-model"), None);
    }

    #[test]
    fn legacy_decision_orders_as_smart_without_decision_reasons() {
        let state = AppState::for_tests(Vec::new(), None);
        let cand = |provider: &str, model: &str| Candidate {
            provider: provider.into(),
            model: model.into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let features = RequestFeatures {
            needs_vision: true,
            ..Default::default()
        };
        let ordered = order_candidates_with_features(
            &state,
            "decision",
            vec![cand("deepseek", "deepseek-chat"), cand("openai", "gpt-4o")],
            Some(&features),
        );
        assert_eq!(ordered.len(), 2, "candidates are kept, not dropped");
        assert!(
            ordered.iter().all(|c| c.decision_reason.is_none()),
            "collapsed decision must not stamp decision reasons: {ordered:?}"
        );
    }

    #[test]
    fn legacy_decision_matches_smart_order() {
        let state = AppState::for_tests(Vec::new(), None);
        let cand = |provider: &str| Candidate {
            provider: provider.into(),
            model: "m".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let _busy: Vec<_> = (0..3)
            .map(|_| state.circuits.begin_request_guard_for_model("busy", "m"))
            .collect();
        let smart = order_candidates(&state, "smart", vec![cand("busy"), cand("idle")]);
        // No features at all (dashboard preview) and features with no signal
        // both reproduce the smart order and stamp no decision reason.
        for features in [None, Some(RequestFeatures::default())] {
            let ordered = order_candidates_with_features(
                &state,
                "decision",
                vec![cand("busy"), cand("idle")],
                features.as_ref(),
            );
            assert_eq!(
                ordered.iter().map(|c| &c.provider).collect::<Vec<_>>(),
                smart.iter().map(|c| &c.provider).collect::<Vec<_>>(),
                "features {features:?}"
            );
            assert!(ordered.iter().all(|c| c.decision_reason.is_none()));
        }
    }

    #[test]
    fn request_features_extracts_signals_and_ignores_plain_chat() {
        let body = serde_json::json!({
            "model": "x",
            "reasoning_effort": "high",
            "tools": [{"type": "function", "function": {"name": "bash"}}],
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "fix this:\n```rust\nfn main() {}\n```"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
            ]}]
        });
        let features = request_features(&body, None, None);
        assert!(features.has_tools && features.code && features.needs_vision);
        assert!(features.reasoning && features.has_signal());

        let plain = serde_json::json!({
            "messages": [{"role": "user", "content": "hello, how are you today?"}]
        });
        let features = request_features(&plain, None, None);
        assert!(!features.has_signal(), "{features:?}");

        let persian = serde_json::json!({
            "messages": [{"role": "user", "content": "سلام دنیا این یک پیام آزمایشی طولانی است"}]
        });
        assert!(request_features(&persian, None, None).non_latin_script);
    }

    #[test]
    fn legacy_decision_combo_resolves_as_smart() {
        let state = AppState::for_tests(Vec::new(), None);
        // Legacy stored spelling: write validation rejects it now
        // (save as "smart"), routing still resolves it as smart.
        managed_combo_with_strategy_unchecked(
            &state,
            "decide",
            "decision",
            vec![
                "deepseek/deepseek-chat".into(),
                "openai/gpt-4o".into(),
                "openrouter/qwen3-coder-free".into(),
            ],
        );
        assert!(!any_decision_combo(&state), "decision collapsed to smart");
        let preview = resolve_candidates(&state, "decide");
        assert_eq!(
            preview[0].model, "qwen3-coder-free",
            "smart: idle + cheapest first: {preview:?}"
        );
        assert!(preview.iter().all(|c| c.decision_reason.is_none()));
    }

    #[test]
    fn context_optimized_orders_by_largest_context_window() {
        let state = AppState::for_tests(Vec::new(), None);
        let cand = |provider: &str, model: &str| Candidate {
            provider: provider.into(),
            model: model.into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        for strategy in ["context-optimized", "context"] {
            let ordered = order_candidates(
                &state,
                strategy,
                vec![
                    cand("deepseek", "deepseek-chat"),
                    cand("gemini", "gemini-2.5-pro"),
                ],
            );
            assert_eq!(ordered[0].provider, "gemini", "{strategy}");
        }
    }

    #[test]
    fn auto_routers_pick_a_fitting_model_instead_of_the_first_listed() {
        let mut state = AppState::for_tests(Vec::new(), None);
        // `providers_with_keys()` only offers providers with a usable
        // credential, so give this one a key.
        state.config.credentials.insert(
            "opencode-go".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );
        // Two opencode-go models with very different windows: `grok-4.5` (500k)
        // and `kimi-k3` (1M). Alphabetically `grok-4.5` comes first, but the
        // bigger request must not pick it.
        let small = resolve_candidates_with(
            &state,
            "auto/fast",
            Some(RequestFit {
                prompt_tokens: 1_000,
                output_tokens: 1_000,
            }),
        );
        assert!(!small.is_empty(), "a small request resolves");
        let big = resolve_candidates_with(
            &state,
            "auto/fast",
            Some(RequestFit {
                prompt_tokens: 900_000,
                output_tokens: 64_000,
            }),
        );
        // Whatever each provider offers, every candidate must be able to hold
        // the request: resolution and the later dispatch filter now agree.
        for candidate in &big {
            assert!(
                candidate_fits(
                    &state,
                    &candidate.provider,
                    &candidate.model,
                    Some(RequestFit {
                        prompt_tokens: 900_000,
                        output_tokens: 64_000
                    })
                ),
                "{} / {} cannot hold 900k+64k",
                candidate.provider,
                candidate.model
            );
        }
        // The 500k-window model must be dropped for the big request...
        assert!(
            !big.iter().any(|c| c.model == "grok-4.5"),
            "grok-4.5 (500k) must not be offered for a 900k prompt: {:?}",
            big.iter().map(|c| c.model.clone()).collect::<Vec<_>>()
        );
        // ...while the small request may still use it.
        assert!(
            small.iter().any(|c| c.provider == "opencode-go"),
            "{:?}",
            small
                .iter()
                .map(|c| format!("{}/{}", c.provider, c.model))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn auto_routers_skip_providers_that_cannot_hold_the_request() {
        let state = state_with_free_lane(&["tiny-free"], &[]);
        // A provider whose every model is tiny is skipped rather than proposed
        // as a guaranteed context failure.
        let fit = RequestFit {
            prompt_tokens: 1_500_000,
            output_tokens: 8_000,
        };
        let candidates = resolve_candidates_with(&state, "auto/chat", Some(fit));
        // Two cases, both honest:
        //  * something fits → only fitting candidates are proposed;
        //  * nothing fits → the unfiltered chain comes back, so the caller
        //    still knows the *model* exists and reports a context-size
        //    error instead of 404 `model_not_found` (a request that is too
        //    large is not an unknown id).
        let any_fits = candidates
            .iter()
            .any(|c| candidate_fits(&state, &c.provider, &c.model, Some(fit)));
        if any_fits {
            for candidate in &candidates {
                assert!(
                    candidate_fits(&state, &candidate.provider, &candidate.model, Some(fit)),
                    "{} / {} was proposed but cannot fit",
                    candidate.provider,
                    candidate.model
                );
            }
        } else {
            assert!(
                !candidates.is_empty(),
                "an oversized auto/* request must still resolve to a chain so the caller can report a context-size error, not 404"
            );
        }
    }

    /// Grouped-scan characterization: the auto, free, and bare-model
    /// provider loops now share one grouped model scan whose lists
    /// already exclude hidden models, instead of rescanning per
    /// provider and per model. A model hidden on one provider must
    /// stay out of every chain for that provider while the sibling
    /// provider advertising the same id still fields it.
    #[test]
    fn grouped_provider_loops_still_exclude_hidden_models() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Isolate the fixture from the built-in free lane and the
        // registry seeds: `for_tests` pins the lane on, and its
        // catalogued free models (plus groq/openai seed models)
        // outrank the unknown-context `zz-` ids, so the capped
        // free pool filled its 12 slots before groq's copy was
        // reached and the presence assertion below judged catalog
        // contents, not hidden-model exclusion. A synced list is
        // authoritative, so each provider fields exactly its two
        // declared ids.
        *state.free_lane_opt_in.write().unwrap() =
            crate::opencode_free::FreeLaneOptIn::disabled();
        for (provider, hidden) in [
            ("openai", vec!["zz-shared-hidden-free".to_string()]),
            ("groq", Vec::new()),
        ] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: format!("grouped-{provider}"),
                    provider: provider.into(),
                    api_key: Some("k".into()),
                    model_list: vec![
                        "zz-shared-visible".into(),
                        "zz-shared-hidden-free".into(),
                    ],
                    synced_at_ms: 1,
                    hidden_models: hidden,
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        // Bare model: both providers advertise the visible id; only
        // groq fields the id openai hides.
        let visible = resolve_candidates(&state, "zz-shared-visible");
        let visible_providers: Vec<&str> =
            visible.iter().map(|c| c.provider.as_str()).collect();
        assert_eq!(visible_providers, vec!["groq", "openai"], "{visible:?}");
        let hidden = resolve_candidates(&state, "zz-shared-hidden-free");
        let hidden_providers: Vec<&str> =
            hidden.iter().map(|c| c.provider.as_str()).collect();
        assert_eq!(hidden_providers, vec!["groq"], "{hidden:?}");
        // Auto roster: one candidate per keyed provider. The hide
        // is openai-local, so openai must field its visible id;
        // groq, which does not hide the `-free` id, may field it.
        let auto = resolve_candidates(&state, "auto/best");
        assert!(
            auto.iter().any(|c| c.provider == "openai"
                && c.model == "zz-shared-visible"),
            "{auto:?}"
        );
        assert!(
            !auto.iter().any(|c| c.provider == "openai"
                && c.model == "zz-shared-hidden-free"),
            "{auto:?}"
        );
        for provider in ["groq", "openai"] {
            assert!(
                auto.iter().any(|c| c.provider == provider),
                "{provider} missing from auto roster: {auto:?}"
            );
        }
        // Free pool: groq's `-free` id is in, openai's hidden copy out.
        let free = free_candidates(&state, "auto/free");
        assert!(
            free.iter()
                .any(|c| c.provider == "groq" && c.model == "zz-shared-hidden-free"),
            "{free:?}"
        );
        assert!(
            !free.iter().any(|c| c.provider == "openai"
                && c.model == "zz-shared-hidden-free"),
            "{free:?}"
        );
    }

    /// auto_usage_contains characterization: the model list it
    /// judges already excludes hidden models, so dropping the
    /// per-model hidden rescan changes nothing — a provider whose
    /// only (synced) model is hidden serves neither auto roster, a
    /// visible `-free` model serves both, a visible paid-only model
    /// serves `auto/best` but not `auto/free`, and an unkeyed
    /// provider serves neither.
    #[test]
    fn auto_usage_contains_still_excludes_hidden_only_providers() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        for (provider, model, hidden) in [
            ("openai", "zz-usage-hidden-free", true),
            ("groq", "zz-usage-hidden-free", false),
            ("anthropic", "zz-usage-paid", false),
        ] {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    id: format!("usage-{provider}"),
                    provider: provider.into(),
                    api_key: Some("k".into()),
                    model_list: vec![model.into()],
                    synced_at_ms: 1,
                    hidden_models: if hidden {
                        vec![model.into()]
                    } else {
                        Vec::new()
                    },
                    enabled: true,
                    ..Default::default()
                })
                .unwrap();
        }
        assert!(!auto_usage_contains(&state, "auto/best", "openai"));
        assert!(!auto_usage_contains(&state, "auto/free", "openai"));
        assert!(auto_usage_contains(&state, "auto/best", "groq"));
        assert!(auto_usage_contains(&state, "auto/free", "groq"));
        assert!(auto_usage_contains(&state, "auto/best", "anthropic"));
        assert!(!auto_usage_contains(&state, "auto/free", "anthropic"));
        assert!(!auto_usage_contains(
            &state,
            "auto/best",
            "zz-no-such-provider"
        ));
        assert!(!auto_usage_contains(
            &state,
            "auto/free",
            "zz-no-such-provider"
        ));
    }

    #[test]
    fn both_free_ids_resolve_to_the_same_scored_chain() {
        let _roster = crate::opencode_free::test_lock();
        let state = state_with_free_lane(&["zen-alpha-free", "zen-beta-free"], &[]);
        let free = resolve_candidates(&state, "auto/free");
        let best = resolve_candidates(&state, "auto/best-free");
        let ids = |c: &[Candidate]| {
            c.iter()
                .map(|x| format!("{}/{}", x.provider, x.model))
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&free), ids(&best), "the two free ids must not diverge");
        assert_free_chain_contract(&free, &["zen-alpha-free", "zen-beta-free"], &[]);

        // ...and neither is re-ordered destructively when used as a combo step,
        // whatever strategy the combo declares (`weighted` would drop the head).
        for strategy in ["weighted", "random", "round-robin"] {
            managed_combo_with_strategy(
                &state,
                &format!("step-{strategy}"),
                strategy,
                vec!["auto/best-free".into()],
            );
            let expanded = resolve_candidates(&state, &format!("step-{strategy}"));
            assert_eq!(
                ids(&expanded),
                ids(&best),
                "strategy {strategy} must not reorder the scored free chain"
            );
        }
    }

    #[test]
    fn free_names_are_advertised_and_alias_each_other() {
        assert!(AUTO_COMBO_NAMES.contains(&"auto/free"));
        assert!(AUTO_FREE_COMBO_NAMES.contains(&"auto/best-free"));
    }

    #[test]
    fn free_auto_combos_resolve_to_the_discovered_zero_cost_roster() {
        let _roster = crate::opencode_free::test_lock();
        // The roster is the discovered zero-cost directory plus whatever
        // zero-cost models the configured providers advertise; this test
        // injects its own ids so it does not depend on host credentials, and
        // pins the contract rather than the roster's contents or order.
        let state = state_with_free_lane(&["zen-alpha-free", "zen-beta-free"], &["zen-paid"]);

        for name in AUTO_FREE_COMBO_NAMES {
            let candidates = resolve_candidates(&state, name);
            assert_free_chain_contract(
                &candidates,
                &["zen-alpha-free", "zen-beta-free"],
                &["zen-paid"],
            );
            // Pedro collapse: candidates carry the canonical auto id
            // (auto/free) even when requested via the legacy spelling
            // (auto/best-free), never the collapsed name.
            assert!(candidates
                .iter()
                .all(|c| c.combo.as_deref() == canonical_auto_name(name)));
        }
    }

    /// Register a dashboard-managed combo with an explicit strategy.
    pub(super) fn managed_combo_with_strategy(
        state: &AppState,
        name: &str,
        strategy: &str,
        providers: Vec<String>,
    ) {
        state
            .combos
            .upsert(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some(strategy.to_string()),
                providers,
                models: vec![],
                targets: vec![],
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
    }

    pub(super) fn managed_combo_with_strategy_unchecked(
        state: &AppState,
        name: &str,
        strategy: &str,
        providers: Vec<String>,
    ) {
        state
            .combos
            .seed_unchecked_for_tests(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some(strategy.to_string()),
                providers,
                models: vec![],
                targets: vec![],
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
    }

    /// Register a dashboard-managed combo (the dashboard path matches a combo
    /// by its exact name, unlike config combos which double as catch-alls).
    pub(super) fn managed_combo(state: &AppState, name: &str, providers: Vec<String>) {
        state
            .combos
            .upsert(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                providers,
                models: vec![],
                targets: vec![],
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
    }

    pub(super) fn managed_combo_unchecked(state: &AppState, name: &str, providers: Vec<String>) {
        state
            .combos
            .seed_unchecked_for_tests(crate::server::combos_admin::ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                providers,
                models: vec![],
                targets: vec![],
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
    }

    #[test]
    fn a_combo_step_can_reference_an_auto_virtual_combo() {
        let _roster = crate::opencode_free::test_lock();
        // `coding-free → auto/free`: the free roster is spliced in as steps.
        let state = state_with_free_lane(&["zen-one-free", "zen-two-free"], &[]);
        managed_combo(&state, "coding-free", vec!["auto/free".into()]);
        let candidates = resolve_candidates(&state, "coding-free");
        let models: Vec<String> = candidates.iter().map(|c| c.model.clone()).collect();
        assert!(models.contains(&"zen-one-free".to_string()), "{models:?}");
        assert!(models.contains(&"zen-two-free".to_string()), "{models:?}");
        // The virtual id itself is never dispatched as a provider.
        assert!(
            candidates
                .iter()
                .all(|c| state.registry.contains(&c.provider)),
            "{:?}",
            candidates
                .iter()
                .map(|c| c.provider.clone())
                .collect::<Vec<_>>()
        );
        assert!(candidates
            .iter()
            .all(|c| c.combo.as_deref() == Some("coding-free")));
    }

    /// Regression: a `round-robin` combo that also contains the scored free
    /// roster must still rotate its leaf steps. Overriding the whole combo to
    /// `priority` (the old fix for keeping the roster's ranking intact) froze
    /// the dispatch to candidate #1 for every request — `coding-free` on the
    /// remote gateway showed 15/15 requests landing on the same model.
    #[test]
    fn round_robin_still_rotates_leaf_steps_when_a_free_step_is_present() {
        let _roster = crate::opencode_free::test_lock();
        let state = state_with_free_lane(&["zen-a-free", "zen-b-free"], &[]);
        managed_combo_with_strategy(
            &state,
            "coding-free",
            "round-robin",
            vec![
                "openrouter/gpt-4o-mini".into(),
                "openrouter/claude-3-haiku".into(),
                "openrouter/gemini-flash".into(),
                "auto/best-free".into(),
            ],
        );

        // The free roster keeps its scored order and stays at the end: the
        // order_locked suffix is exactly the chain `auto/best-free` resolves
        // to on its own, injected ids included.
        let free_chain: Vec<String> = resolve_candidates(&state, "auto/best-free")
            .iter()
            .map(|c| format!("{}/{}", c.provider, c.model))
            .collect();
        assert_free_chain_contract(
            &resolve_candidates(&state, "auto/best-free"),
            &["zen-a-free", "zen-b-free"],
            &[],
        );
        let leaf_models = ["gpt-4o-mini", "claude-3-haiku", "gemini-flash"];

        // …while the leaf steps rotate across calls, and every call still
        // visits each free step in the same scored order.
        let mut heads = std::collections::HashSet::new();
        for _ in 0..6 {
            let candidates = resolve_candidates(&state, "coding-free");
            let suffix: Vec<String> = candidates
                .iter()
                .filter(|c| c.order_locked)
                .map(|c| format!("{}/{}", c.provider, c.model))
                .collect();
            assert_eq!(
                suffix, free_chain,
                "the free steps must keep their scored order on every rotation"
            );
            assert!(
                candidates[candidates.len() - suffix.len()..]
                    .iter()
                    .all(|c| c.order_locked),
                "the free roster stays as the locked tail of the chain"
            );
            let head = candidates.first().unwrap().model.clone();
            assert!(
                leaf_models.contains(&head.as_str()),
                "rotation must head the chain with a leaf step, saw {head}"
            );
            heads.insert(head);
        }
        assert!(
            heads.len() > 1,
            "round-robin must rotate the leaf steps, saw only {heads:?}"
        );
    }

    #[test]
    fn nested_round_robin_rotates_its_members_under_a_priority_outer() {
        let state = AppState::for_tests(Vec::new(), None);
        managed_combo_with_strategy(
            &state,
            "inner-rr",
            "round-robin",
            vec![
                "groq/llama-3.1-8b-instant".into(),
                "groq/llama-3.1-70b-versatile".into(),
            ],
        );
        managed_combo(
            &state,
            "outer",
            vec!["inner-rr".into(), "openai/gpt-4o".into()],
        );

        let mut heads = std::collections::HashSet::new();
        for _ in 0..8 {
            let candidates = resolve_candidates(&state, "outer");
            heads.insert(candidates.first().unwrap().model.clone());
            // The block is never split: its two members stay adjacent.
            assert_eq!(
                candidates[..2]
                    .iter()
                    .map(|c| c.provider.as_str())
                    .collect::<Vec<_>>(),
                vec!["groq", "groq"]
            );
        }
        assert!(
            heads.len() > 1,
            "the nested round-robin must rotate: {heads:?}"
        );
    }

    #[test]
    fn outer_round_robin_rotates_step_blocks_and_keeps_their_inner_order() {
        let state = AppState::for_tests(Vec::new(), None);
        managed_combo(
            &state,
            "block-a",
            vec!["groq/a-one".into(), "groq/a-two".into()],
        );
        managed_combo(
            &state,
            "block-b",
            vec!["openai/b-one".into(), "openai/b-two".into()],
        );
        managed_combo_with_strategy(
            &state,
            "outer",
            "round-robin",
            vec!["block-a".into(), "block-b".into()],
        );

        for _ in 0..8 {
            let ids: Vec<String> = resolve_candidates(&state, "outer")
                .iter()
                .map(|c| c.model.clone())
                .collect();
            assert!(
                ids == vec!["a-one", "a-two", "b-one", "b-two"]
                    || ids == vec!["b-one", "b-two", "a-one", "a-two"],
                "outer round-robin must move whole blocks, got {ids:?}"
            );
        }
    }

    #[test]
    fn nested_step_weight_scales_every_member_of_its_block() {
        let state = AppState::for_tests(Vec::new(), None);
        managed_combo(&state, "inner", vec!["groq/a".into(), "groq/b".into()]);
        managed_combo(&state, "outer", vec!["inner=2".into()]);
        let candidates = resolve_candidates(&state, "outer");
        assert_eq!(candidates.len(), 2);
        assert!(candidates.iter().all(|c| c.weight == 2.0), "{candidates:?}");
    }

    #[test]
    fn hidden_members_are_filtered_before_the_nested_block_is_ordered() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                custom_kind: None,
                oauth: Default::default(),
                id: "hidden-groq".into(),
                provider: "groq".into(),
                name: "Groq".into(),
                api_key: Some("k-groq".into()),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["a".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: vec!["a".into()],
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            })
            .unwrap();
        managed_combo_with_strategy(
            &state,
            "inner-rr",
            "round-robin",
            vec!["groq/a".into(), "groq/b".into(), "groq/c".into()],
        );
        managed_combo(&state, "outer", vec!["inner-rr".into()]);

        for _ in 0..8 {
            let models: Vec<String> = resolve_candidates(&state, "outer")
                .iter()
                .map(|c| c.model.clone())
                .collect();
            assert_eq!(
                models.len(),
                2,
                "the hidden member must leave no slot: {models:?}"
            );
            assert!(!models.contains(&"a".to_string()), "{models:?}");
        }
    }

    #[test]
    fn nested_round_robin_preview_is_stable() {
        let state = AppState::for_tests(Vec::new(), None);
        managed_combo_with_strategy(
            &state,
            "inner-rr",
            "round-robin",
            vec!["groq/a".into(), "groq/b".into()],
        );
        managed_combo(&state, "outer", vec!["inner-rr".into(), "openai/c".into()]);
        let _guard = PreviewGuard::enter();
        let first: Vec<String> = resolve_candidates(&state, "outer")
            .iter()
            .map(|c| c.model.clone())
            .collect();
        for _ in 0..8 {
            let again: Vec<String> = resolve_candidates(&state, "outer")
                .iter()
                .map(|c| c.model.clone())
                .collect();
            assert_eq!(again, first, "a preview read must not rotate the chain");
        }
    }

    #[test]
    fn a_combo_step_can_reference_another_combo() {
        let state = AppState::for_tests(Vec::new(), None);
        managed_combo(&state, "leaf-combo", vec!["openai/gpt-4o".into()]);
        managed_combo(
            &state,
            "parent-combo",
            vec!["leaf-combo".into(), "groq/llama-3.1-8b-instant=2".into()],
        );
        let candidates = resolve_candidates(&state, "parent-combo");
        let ids: Vec<String> = candidates
            .iter()
            .map(|c| format!("{}/{}", c.provider, c.model))
            .collect();
        assert_eq!(ids[0], "openai/gpt-4o", "{ids:?}");
        assert!(
            ids.contains(&"groq/llama-3.1-8b-instant".to_string()),
            "{ids:?}"
        );
        // the weight on the referencing step scales the expanded leaves
        let weighted = candidates.iter().find(|c| c.provider == "groq").unwrap();
        assert_eq!(weighted.weight, 2.0);
    }

    #[test]
    fn a_step_pin_rides_on_the_candidate_and_innermost_wins() {
        use crate::server::combos_admin::{ComboTarget, ManagedCombo};
        let state = AppState::for_tests(Vec::new(), None);
        let target = |spec: &str, pin: Option<&str>| ComboTarget {
            target: spec.to_string(),
            enabled: true,
            connection_id: pin.map(str::to_string),
            ..Default::default()
        };
        let store = |name: &str, targets: Vec<ComboTarget>| {
            state.combos.upsert(ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                providers: vec![],
                models: vec![],
                targets,
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
        };
        store(
            "inner",
            vec![
                target("openai/gpt-4o", Some("conn-inner")),
                target("groq/llama-3.1-8b-instant", None),
            ],
        );
        store(
            "outer",
            vec![
                target("inner", Some("conn-outer")),
                target("anthropic/claude-sonnet-4", Some("conn-leaf")),
                target("openai/gpt-4o-mini", None),
            ],
        );
        let candidates = resolve_candidates(&state, "outer");
        let pin_of = |model: &str| {
            candidates
                .iter()
                .find(|c| c.model == model)
                .unwrap_or_else(|| panic!("{model} in {candidates:?}"))
                .pinned_connection_id
                .as_deref()
        };
        assert_eq!(pin_of("gpt-4o"), Some("conn-inner"), "innermost pin wins");
        assert_eq!(
            pin_of("llama-3.1-8b-instant"),
            Some("conn-outer"),
            "outer pin fills an unpinned nested step"
        );
        assert_eq!(pin_of("claude-sonnet-4"), Some("conn-leaf"));
        assert_eq!(pin_of("gpt-4o-mini"), None, "unpinned stays unpinned");
    }

    #[test]
    fn a_step_subset_rides_on_the_candidate_and_innermost_wins() {
        use crate::server::combos_admin::{ComboTarget, ManagedCombo};
        let state = AppState::for_tests(Vec::new(), None);
        let subset = |spec: &str, ids: &[&str]| ComboTarget {
            target: spec.to_string(),
            enabled: true,
            allowed_connection_ids: ids.iter().map(|id| id.to_string()).collect(),
            ..Default::default()
        };
        let store = |name: &str, targets: Vec<ComboTarget>| {
            state.combos.upsert(ManagedCombo {
                id: format!("combo_test_{name}"),
                name: name.to_string(),
                strategy: Some("priority".into()),
                providers: vec![],
                models: vec![],
                targets,
                enabled: true,
                default_model: None,
                tags: vec![],
                created_at_ms: 0,
                ..Default::default()
            });
        };
        store(
            "inner-sub",
            vec![
                subset("openai/gpt-4o", &["conn-a", "conn-b"]),
                subset("groq/llama-3.1-8b-instant", &[]),
            ],
        );
        store(
            "outer-sub",
            vec![
                subset("inner-sub", &["conn-outer"]),
                subset("anthropic/claude-sonnet-4", &["conn-leaf"]),
                subset("openai/gpt-4o-mini", &[]),
            ],
        );
        let candidates = resolve_candidates(&state, "outer-sub");
        let subset_of = |model: &str| {
            candidates
                .iter()
                .find(|c| c.model == model)
                .unwrap_or_else(|| panic!("{model} in {candidates:?}"))
                .allowed_connection_ids
                .clone()
        };
        assert_eq!(
            subset_of("gpt-4o"),
            vec!["conn-a", "conn-b"],
            "innermost subset wins over the outer step's"
        );
        assert_eq!(
            subset_of("llama-3.1-8b-instant"),
            vec!["conn-outer"],
            "outer subset fills an unrestricted nested step"
        );
        assert_eq!(subset_of("claude-sonnet-4"), vec!["conn-leaf"]);
        assert!(
            subset_of("gpt-4o-mini").is_empty(),
            "empty stays unrestricted"
        );

        // account_allowed: subset membership, pin intersection.
        let restricted = candidates.iter().find(|c| c.model == "gpt-4o").unwrap();
        assert!(restricted.account_allowed("conn-a"));
        assert!(!restricted.account_allowed("conn-outer"));
        assert!(restricted.account_restricted());
        let open = candidates
            .iter()
            .find(|c| c.model == "gpt-4o-mini")
            .unwrap();
        assert!(open.account_allowed("anything"));
        assert!(!open.account_restricted());
    }

    #[test]
    fn candidate_gate_and_skip_reason_follow_pin_subset_truth() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let connection = |id: &str, provider: &str| {
            crate::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                custom_kind: None,
                oauth: Default::default(),
                id: id.into(),
                provider: provider.into(),
                name: id.into(),
                api_key: Some(format!("k-{id}")),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: Vec::new(),
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: Vec::new(),
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            }
        };
        for (id, provider) in [
            ("conn-a", "openai"),
            ("conn-b", "openai"),
            ("conn-x", "groq"),
        ] {
            state
                .provider_connections
                .upsert(connection(id, provider))
                .unwrap();
        }
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("k-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        state.refresh_account_pool("groq", vec![account("conn-x")]);
        // Sibling conn-b cools (circuit + this model); conn-a is fresh
        // and has no circuit entry at all.
        state.circuits.record_failure(
            "openai#conn-b",
            crate::errors::FailureKind::RateLimit,
            false,
            crate::registry::AuthType::ApiKey,
        );
        state.circuits.record_account_model_failure(
            "openai",
            "gpt-4o",
            "openai#conn-b",
            crate::errors::FailureKind::RateLimit,
            false,
        );
        let candidate = |pin: Option<&str>, subset: &[&str]| Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: pin.map(str::to_string),
            allowed_connection_ids: subset.iter().map(|id| id.to_string()).collect(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        // Fresh pinned/subset account serves while the sibling cools.
        for fresh in [candidate(Some("conn-a"), &[]), candidate(None, &["conn-a"])] {
            assert_eq!(
                candidate_circuit_gate(&state, &fresh),
                CandidateCircuitGate::Serviceable
            );
            assert_eq!(candidate_skip_reason(&state, &fresh), None);
            assert_eq!(candidate_wait_ms(&state, &fresh), 0);
            assert_eq!(candidate_model_cooldown_ms(&state, &fresh), 0);
        }
        // Cooling pinned account: blocked with its own wait, never
        // rescued by the fresh sibling, Retry-After truth > 0.
        let pinned_cooling = candidate(Some("conn-b"), &[]);
        assert!(matches!(
            candidate_circuit_gate(&state, &pinned_cooling),
            CandidateCircuitGate::Blocked(wait) if wait > 0
        ));
        assert!(candidate_skip_reason(&state, &pinned_cooling)
            .is_some_and(|reason| reason.contains("retry in")));
        assert!(candidate_wait_ms(&state, &pinned_cooling) > 0);
        assert!(candidate_model_cooldown_ms(&state, &pinned_cooling) > 0);
        // Misconfigured restrictions are skips, not would-serve.
        let wrong_provider = candidate(Some("conn-x"), &[]);
        assert_eq!(
            candidate_circuit_gate(&state, &wrong_provider),
            CandidateCircuitGate::NoLane
        );
        assert!(candidate_skip_reason(&state, &wrong_provider)
            .is_some_and(|reason| reason.contains("belongs to provider groq")));
        let pin_outside_subset = candidate(Some("conn-a"), &["conn-b"]);
        assert!(candidate_skip_reason(&state, &pin_outside_subset)
            .is_some_and(|reason| reason.contains("outside the allowed subset")));
        let subset_wrong_provider = candidate(None, &["conn-x"]);
        assert!(candidate_skip_reason(&state, &subset_wrong_provider)
            .is_some_and(|reason| reason.contains("none of the 1 allowed connections")));
        // No credential at all: empty quota keys are not a bypass.
        let mut no_credential = candidate(None, &[]);
        no_credential.provider = "anthropic".into();
        assert!(candidate_skip_reason(&state, &no_credential)
            .is_some_and(|reason| reason.contains("no connection or credential")));
        // Ban names itself in the skip reason.
        state.circuits.ban_model("openai", "gpt-4o");
        assert!(candidate_skip_reason(&state, &candidate(Some("conn-a"), &[]))
            .is_some_and(|reason| reason.contains("model banned")));
    }

    #[test]
    fn free_lane_lanes_follow_opt_in_mode_and_designated_truth() {
        let _guard = crate::opencode_free::test_lock();
        crate::opencode_free::install_live(vec!["lane-truth-free".to_string()]);
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        *state.free_lane_opt_in.write().unwrap() = crate::opencode_free::FreeLaneOptIn {
            enabled: true,
            source: "settings",
        };
        let account = |id: &str, designated: bool| crate::state::AccountCredential {
            free_lane_account: designated,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("sk-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        // Undesignated paid account under the candidate's alias,
        // designated account under the other alias: dispatch unions
        // designated across aliases and never touches the paid key.
        state.refresh_account_pool("opencode", vec![account("paid", false)]);
        state.refresh_account_pool("opencode-zen", vec![account("free", true)]);
        for (id, provider, designated) in
            [("paid", "opencode", false), ("free", "opencode-zen", true)]
        {
            state
                .provider_connections
                .upsert(crate::server::providers_admin::ProviderConnection {
                    free_lane_account: designated,
                    custom_kind: None,
                    oauth: Default::default(),
                    id: id.into(),
                    provider: provider.into(),
                    name: id.into(),
                    api_key: Some(format!("sk-{id}")),
                    base_url: None,
                    api_type: None,
                    force_responses_upstream: None,
                    chat_path: None,
                    search_provider: None,
                    account_id: None,
                    proxy_url: None,
                    model_list: Vec::new(),
                    synced_models: Vec::new(),
                    model_metadata: std::collections::HashMap::new(),
                    synced_at_ms: 0,
                    hidden_models: Vec::new(),
                    enabled: true,
                    priority: None,
                    created_at_ms: 0,
                    requires_plain_string_content: false,
                    allow_internal: None,
                    allow_internal_inferred: false,
                    allow_internal_token_url: false,
                })
                .unwrap();
        }
        let candidate = |pin: Option<&str>| Candidate {
            provider: "opencode".into(),
            model: "lane-truth-free".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: pin.map(str::to_string),
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let lane_ids = |state: &AppState, cand: &Candidate| {
            candidate_lanes(state, cand)
                .iter()
                .map(|lane| lane.connection_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lane_ids(&state, &candidate(None)),
            vec![Some("free".to_string()), None],
            "auto: designated (other alias) + anonymous, never paid"
        );
        state.config.opencode_free_credential_mode =
            crate::opencode_free_budget::CredentialMode::Key;
        assert_eq!(
            lane_ids(&state, &candidate(None)),
            vec![Some("free".to_string())],
            "key mode: no anonymous fallback while designated exists"
        );
        state.config.opencode_free_credential_mode =
            crate::opencode_free_budget::CredentialMode::Public;
        assert_eq!(
            lane_ids(&state, &candidate(None)),
            vec![None],
            "public mode: account pool ignored"
        );
        assert!(
            lane_ids(&state, &candidate(Some("free"))).is_empty(),
            "pinned designated cannot serve in public mode"
        );
        state.config.opencode_free_credential_mode =
            crate::opencode_free_budget::CredentialMode::Auto;
        assert!(
            lane_ids(&state, &candidate(Some("paid"))).is_empty(),
            "pinned undesignated account is not a free lane"
        );
        assert!(candidate_skip_reason(&state, &candidate(Some("paid")))
            .is_some_and(|reason| reason.contains("not a designated free-lane account")));
        *state.free_lane_opt_in.write().unwrap() =
            crate::opencode_free::FreeLaneOptIn::disabled();
        assert!(
            lane_ids(&state, &candidate(None)).is_empty(),
            "opt-in off: no free lanes at all"
        );
        assert!(candidate_skip_reason(&state, &candidate(None))
            .is_some_and(|reason| reason.contains("not opted in")));
    }

    #[test]
    fn free_lane_denial_and_gate_are_truth_gates_not_reclassification() {
        let _guard = crate::opencode_free::test_lock();
        crate::opencode_free::reset_for_tests();
        crate::opencode_free::install_live(vec!["lane-gate-free".to_string()]);
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        *state.free_lane_opt_in.write().unwrap() = crate::opencode_free::FreeLaneOptIn {
            enabled: true,
            source: "settings",
        };
        let account = |id: &str, designated: bool, key: Option<&str>| {
            crate::state::AccountCredential {
                free_lane_account: designated,
                connection_id: id.into(),
                name: id.into(),
                api_key: key.map(str::to_string),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                proxy_url: None,
            }
        };
        state.refresh_account_pool(
            "opencode",
            vec![
                account("paid", false, Some("sk-paid")),
                account("free", true, Some("sk-free")),
            ],
        );
        let candidate = Candidate {
            provider: "opencode".into(),
            model: "lane-gate-free".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        assert!(candidate_truth(&state, &candidate).serviceable());
        // A learned region denial gates the free lane; it must not
        // reclassify the candidate as ordinary (paid sibling lane).
        crate::opencode_free::record_verdict(
            "lane-gate-free",
            "opencode",
            403,
            r#"{"error":{"type":"RegionError"}}"#,
            None,
        );
        let truth = candidate_truth(&state, &candidate);
        assert!(!truth.serviceable());
        assert_eq!(truth.disposition(), DispatchDisposition::HardSkip);
        assert!(
            truth
                .lanes
                .iter()
                .all(|lane| lane.lane.connection_id.as_deref() != Some("paid")),
            "denied free model must never offer the undesignated account"
        );
        assert!(truth
            .skip_reason()
            .is_some_and(|reason| reason.contains("denied")));
        // Lane gate park is a truth gate on every free lane.
        crate::opencode_free::reset_for_tests();
        crate::opencode_free::install_live(vec!["lane-gate-free".to_string()]);
        crate::opencode_free::note_lane_gate(crate::time::now_ms_u128());
        let truth = candidate_truth(&state, &candidate);
        assert_eq!(truth.disposition(), DispatchDisposition::HardSkip);
        assert!(truth
            .skip_reason()
            .is_some_and(|reason| reason.contains("gate parked")));
        crate::opencode_free::reset_for_tests();
        // Credential-less designated account in key mode: no lane,
        // and the reason names the credential, not the designation.
        state.refresh_account_pool("opencode", vec![account("free", true, None)]);
        state.config.opencode_free_credential_mode =
            crate::opencode_free_budget::CredentialMode::Key;
        let truth = candidate_truth(&state, &candidate);
        assert_eq!(truth.disposition(), DispatchDisposition::NoLane);
        assert!(truth
            .skip_reason()
            .is_some_and(|reason| reason.contains("no usable credential")));
        crate::opencode_free::reset_for_tests();
    }

    #[test]
    fn saturation_is_visible_and_mixed_lanes_queue_not_block() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("sk-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        state.circuits.set_concurrency_limit(1);
        let _slot = state.circuits.begin_request_guard("openai#conn-a");
        state.circuits.record_failure(
            "openai#conn-b",
            crate::errors::FailureKind::RateLimit,
            false,
            crate::registry::AuthType::ApiKey,
        );
        let candidate = Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        // Saturated lane beside a cooling lane queues for its slot;
        // it is not hard-blocked on the cooling lane's reset, and
        // the skip reason names saturation, not a reset wait.
        assert_eq!(
            candidate_circuit_gate(&state, &candidate),
            CandidateCircuitGate::Saturated
        );
        assert!(candidate_skip_reason(&state, &candidate)
            .is_some_and(|reason| reason.contains("concurrency cap")));
        // Affinity eligibility counts serviceable lanes, not raw
        // lanes: one saturated + one cooling = no eligible pool.
        assert!(!affinity_pool_eligible(&state, &candidate));
        assert!(!affinity_combo_eligible(&state, std::slice::from_ref(&candidate)));
    }

    #[test]
    fn truth_snapshot_shares_roster_but_judges_live_gates_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("sk-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        let candidate = |model: &str, pin: Option<&str>, allowed: Vec<&str>| Candidate {
            provider: "openai".into(),
            model: model.into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: pin.map(str::to_string),
            allowed_connection_ids: allowed.into_iter().map(str::to_string).collect(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let lane_ids = |truth: &CandidateTruth| {
            truth
                .lanes
                .iter()
                .map(|lane| lane.lane.connection_id.clone())
                .collect::<Vec<_>>()
        };
        // Same verdicts as fresh truth for every restriction shape
        // sharing the provider, including a pin with no lane whose
        // reason resolves through the snapshot.
        let snapshot = CandidateTruthSnapshot::new();
        for cand in [
            candidate("gpt-4o", None, Vec::new()),
            candidate("gpt-4o-mini", Some("conn-b"), Vec::new()),
            candidate("gpt-4o", None, vec!["conn-a"]),
            candidate("gpt-4o", Some("missing"), Vec::new()),
        ] {
            let fresh = candidate_truth(&state, &cand);
            let shared = candidate_truth_in(&state, &cand, &snapshot);
            assert_eq!(lane_ids(&shared), lane_ids(&fresh), "{cand:?}");
            assert_eq!(shared.serviceable(), fresh.serviceable(), "{cand:?}");
            assert_eq!(shared.skip_reason(), fresh.skip_reason(), "{cand:?}");
            assert_eq!(shared.disposition(), fresh.disposition(), "{cand:?}");
        }
        // The roster is pinned for the snapshot's call: a pool edit
        // mid-poll does not mix two rosters into one payload, while
        // fresh truth (the next poll / dispatch) sees the new pool.
        state.refresh_account_pool("openai", vec![account("conn-c")]);
        let shared = candidate_truth_in(&state, &candidate("gpt-4o", None, Vec::new()), &snapshot);
        assert_eq!(
            lane_ids(&shared),
            vec![Some("conn-a".to_string()), Some("conn-b".to_string())]
        );
        let fresh = candidate_truth(&state, &candidate("gpt-4o", None, Vec::new()));
        assert_eq!(lane_ids(&fresh), vec![Some("conn-c".to_string())]);
        // Live gates are not snapshotted: a circuit failure recorded
        // after the snapshot still blocks its lanes on re-judge.
        assert!(shared.serviceable());
        for key in ["openai#conn-a", "openai#conn-b"] {
            state.circuits.record_failure(
                key,
                crate::errors::FailureKind::RateLimit,
                false,
                crate::registry::AuthType::ApiKey,
            );
        }
        let shared = candidate_truth_in(&state, &candidate("gpt-4o", None, Vec::new()), &snapshot);
        assert!(!shared.serviceable());
        assert_eq!(shared.disposition(), DispatchDisposition::SoftSkip);
    }

    #[test]
    fn candidate_identity_distinguishes_sibling_pins_not_duplicates() {
        let base = Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let mut pin_a = base.clone();
        pin_a.pinned_connection_id = Some("conn-a".into());
        let mut pin_b = base.clone();
        pin_b.pinned_connection_id = Some("conn-b".into());
        assert_ne!(pin_a.identity(), pin_b.identity());
        assert_ne!(pin_a.identity(), base.identity());
        let mut subset_ab = base.clone();
        subset_ab.allowed_connection_ids = vec!["conn-b".into(), "conn-a".into(), "conn-a".into()];
        let mut subset_ba = base.clone();
        subset_ba.allowed_connection_ids = vec!["conn-a".into(), "conn-b".into()];
        assert_eq!(subset_ab.identity(), subset_ba.identity());
        // Delimiter-bearing ids cannot collide across fields.
        let mut tricky = base.clone();
        tricky.provider = "openai;5:gpt-4o".into();
        tricky.model = "x".into();
        assert_ne!(tricky.identity(), base.identity());
    }

    #[test]
    fn lane_truth_surfaces_agree_across_generated_lane_states() {
        use LaneBlockClass::*;
        let component = |wait: i64, reason: &'static str, class: LaneBlockClass| {
            LaneComponent::new(wait, reason, "account", class, 1)
        };
        let mut subscription_unknown = component(0, "subscription-quota", Soft);
        subscription_unknown.unknown_reset = true;
        // Every lane-state family dispatch/health/skip/order/
        // affinity/probe must judge identically.
        let variants: Vec<Vec<LaneComponent>> = vec![
            vec![],
            vec![component(0, "saturated", Queueable)],
            vec![component(200, "rate-queue", Queueable)],
            vec![component(5_000, "circuit-cooldown", Soft)],
            vec![component(5_000, "model-cooldown", Soft)],
            vec![subscription_unknown],
            vec![component(60_000, "quota-exhausted", Hard)],
            vec![component(10_000, "model-banned", Hard)],
            vec![
                component(5_000, "circuit-cooldown", Soft),
                component(60_000, "quota-exhausted", Hard),
            ],
            vec![
                component(0, "saturated", Queueable),
                component(60_000, "quota-exhausted", Hard),
            ],
            vec![
                component(200, "rate-queue", Queueable),
                component(5_000, "circuit-cooldown", Soft),
            ],
        ];
        let lane = |index: usize, components: Vec<LaneComponent>| LaneTruth {
            lane: CandidateLane {
                connection_id: Some(format!("conn-{index}")),
                account_label: Some(format!("conn-{index}")),
                quota_key: format!("conn-{index}"),
                circuit_key: format!("openai#conn-{index}"),
                free_bucket: None,
            },
            components,
        };
        for (a_index, a) in variants.iter().enumerate() {
            for (b_index, b) in variants.iter().enumerate() {
                let lanes = vec![lane(0, a.clone()), lane(1, b.clone())];
                let truth = CandidateTruth {
                    id: "test".into(),
                    provider: "openai".into(),
                    model: "gpt-4o".into(),
                    quota_only: false,
                    lanes: lanes.clone(),
                    no_lane_reason: None,
                    warm_probe_possible: false,
                };
                let ctx = format!("lane states {a_index}x{b_index}");
                let any_serviceable = lanes.iter().any(|l| l.serviceable());
                assert_eq!(truth.serviceable(), any_serviceable, "{ctx}");
                assert_eq!(truth.skip_reason().is_none(), any_serviceable, "{ctx}");
                let any_proceed = lanes
                    .iter()
                    .any(|l| l.serviceable() || l.queueable_only());
                let expected_disposition = if any_proceed {
                    DispatchDisposition::Proceed
                } else if lanes.iter().any(|l| l.soft_only()) {
                    DispatchDisposition::SoftSkip
                } else {
                    DispatchDisposition::HardSkip
                };
                assert_eq!(truth.disposition(), expected_disposition, "{ctx}");
                let expected_rank = if any_serviceable {
                    0
                } else if any_proceed {
                    1
                } else if expected_disposition == DispatchDisposition::SoftSkip {
                    2
                } else {
                    3
                };
                assert_eq!(truth.order_rank(), expected_rank, "{ctx}");
                assert_eq!(
                    truth.dispatch_lane_ids().len(),
                    lanes
                        .iter()
                        .filter(|l| l.serviceable() || l.queueable_only())
                        .count(),
                    "{ctx}"
                );
                assert_eq!(
                    truth.probe_lane_ids().len(),
                    lanes.iter().filter(|l| !l.hard_blocked()).count(),
                    "{ctx}"
                );
                assert_eq!(
                    truth.eligible_account_keys().len(),
                    lanes
                        .iter()
                        .filter(|l| l.serviceable() || l.queueable_only())
                        .count(),
                    "{ctx}"
                );
                assert_eq!(
                    truth.serviceable_account_keys().len(),
                    lanes.iter().filter(|l| l.serviceable()).count(),
                    "{ctx}"
                );
                if any_serviceable {
                    assert_eq!(truth.known_wait_ms(), None, "{ctx}");
                    assert_eq!(truth.wait_ms(), 0, "{ctx}");
                } else {
                    // Known wait is the earliest lane freeing whose
                    // reset is published; unknown lanes never drag
                    // it to a promise.
                    let expected = lanes
                        .iter()
                        .filter_map(|l| l.known_wait_ms())
                        .filter(|wait| *wait > 0)
                        .min();
                    assert_eq!(truth.known_wait_ms(), expected, "{ctx}");
                }
            }
        }
    }

    #[test]
    fn cross_lane_gates_never_mix_into_a_serviceable_lane() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("sk-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        // conn-a cools only this model; conn-b's circuit cools.
        // Per-gate any-lane judging passed both gates; no single
        // lane can serve.
        state.circuits.record_account_model_failure(
            "openai",
            "gpt-4o",
            "openai#conn-a",
            crate::errors::FailureKind::RateLimit,
            false,
        );
        state.circuits.record_failure(
            "openai#conn-b",
            crate::errors::FailureKind::RateLimit,
            false,
            crate::registry::AuthType::ApiKey,
        );
        let candidate = Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let truth = candidate_truth(&state, &candidate);
        assert!(!truth.serviceable());
        assert_eq!(truth.disposition(), DispatchDisposition::SoftSkip);
        assert!(truth.skip_reason().is_some());
        assert!(!affinity_pool_eligible(&state, &candidate));
        assert!(truth.dispatch_lane_ids().is_empty());
        assert_eq!(truth.probe_lane_ids().len(), 2);
        // Affinity keys name serviceable lanes only: with conn-b
        // fresh again, only conn-b is pin-eligible.
        state.circuits.record_success("openai#conn-b");
        let (_, _, _, spendable, account_keys) =
            candidate_quota(&state, &candidate, crate::router::quota::now_ms());
        assert!(spendable);
        assert_eq!(account_keys, vec!["conn-b".to_string()]);
        // Ordering: the blocked pin never leads the fresh pin,
        // even under declared priority order.
        let mut blocked_pin = candidate.clone();
        blocked_pin.pinned_connection_id = Some("conn-a".into());
        let mut fresh_pin = candidate.clone();
        fresh_pin.pinned_connection_id = Some("conn-b".into());
        let ordered = order_candidates(&state, "priority", vec![blocked_pin, fresh_pin]);
        assert_eq!(
            ordered[0].pinned_connection_id.as_deref(),
            Some("conn-b"),
            "blocked lane must not lead ordering"
        );
    }

    #[test]
    fn candidate_promoted_over_blocked_predecessor_is_marked_fallback() {
        // Lane-truth partition moves a serviceable candidate ahead
        // of a blocked predecessor in strategy order: whoever then
        // serves is fallback, even though the blocked head was
        // never attempted. chat_core ORs this flag into
        // candidate_is_fallback.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("test-key-{id}")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        state.circuits.record_account_model_failure(
            "openai",
            "gpt-4o",
            "openai#conn-a",
            crate::errors::FailureKind::RateLimit,
            false,
        );
        let pin = |id: &str| Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: Some(id.into()),
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let ordered = order_candidates(
            &state,
            "priority",
            vec![pin("conn-a"), pin("conn-b")],
        );
        assert_eq!(ordered[0].pinned_connection_id.as_deref(), Some("conn-b"));
        assert!(
            ordered[0].promoted_over_blocked,
            "fresh pin promoted over the blocked head serves as fallback"
        );
        assert!(
            !ordered[1].promoted_over_blocked,
            "the blocked candidate itself was promoted over nobody"
        );
        // Declared fresh-first: no promotion, no fallback mark.
        let ordered = order_candidates(
            &state,
            "priority",
            vec![pin("conn-b"), pin("conn-a")],
        );
        assert_eq!(ordered[0].pinned_connection_id.as_deref(), Some("conn-b"));
        assert!(
            !ordered[0].promoted_over_blocked,
            "first choice serving first is not fallback"
        );
    }

    #[test]
    fn subscription_provider_reading_never_gates_a_fresh_managed_pin() {
        let _guard = crate::opencode_quota::serial_test_guard();
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some(format!("sk-{id}-subscription")),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("opencode-go", vec![account("conn-a")]);
        let now = crate::opencode_quota::now_ms();
        let exhausted = crate::opencode_quota::Usage {
            provider: "opencode-go".into(),
            fetched_at_ms: now,
            rolling: Some(crate::opencode_quota::Window {
                status: "rate-limited".into(),
                used_percent: 100.0,
                resets_at_ms: Some(now + 3_600_000),
            }),
            ..Default::default()
        };
        // Provider-keyed reading exhausted (tightest credential);
        // the pinned credential's own reading is fresh and healthy.
        crate::opencode_quota::install(exhausted);
        crate::opencode_quota::install_for(
            &crate::usage_probe::credential_id("sk-conn-a-subscription"),
            crate::opencode_quota::Usage {
                provider: "opencode-go".into(),
                fetched_at_ms: now,
                rolling: Some(crate::opencode_quota::Window {
                    status: "ok".into(),
                    used_percent: 10.0,
                    resets_at_ms: None,
                }),
                ..Default::default()
            },
        );
        let candidate = Candidate {
            provider: "opencode-go".into(),
            model: "subscription-paid-model".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: Some("conn-a".into()),
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        assert_eq!(
            subscription_exhausted_wait_ms(&state, &candidate),
            None,
            "fresh pinned credential must not be gated by the provider reading"
        );
        crate::opencode_quota::clear();
    }

    #[test]
    fn an_unsaved_combo_dry_runs_with_skip_reasons_and_stores_nothing() {
        use crate::server::combos_admin::{ComboTarget, ManagedCombo};
        let state = AppState::for_tests(Vec::new(), None);
        // Nested-name verdicts come from one snapshot of enabled
        // managed + config names: an enabled nested combo (either
        // spelling) is known, a disabled-only name is not.
        managed_combo_unchecked(&state, "known-nested", vec!["openai/gpt-4o".into()]);
        state.combos.seed_unchecked_for_tests(ManagedCombo {
            id: "combo_test_disabled-nested".into(),
            name: "disabled-nested".into(),
            strategy: Some("priority".into()),
            providers: vec!["openai/gpt-4o".into()],
            enabled: false,
            ..Default::default()
        });
        let step = |spec: &str, enabled: bool| ComboTarget {
            target: spec.to_string(),
            enabled,
            ..Default::default()
        };
        let draft = ManagedCombo {
            name: "draft".into(),
            strategy: Some("priority".into()),
            targets: vec![
                step("openai/gpt-4o", true),
                step("groq/llama-3.1-8b-instant", false),
                step("draft", true),
                step("no-such-provider/model", true),
                step("known-nested", true),
                step("combo/known-nested", true),
                step("disabled-nested", true),
            ],
            max_retries: 2,
            failover_on_429: false,
            ..Default::default()
        };
        let candidates = resolve_unsaved_combo(&state, &draft);
        let ids: Vec<String> = candidates
            .iter()
            .map(|c| format!("{}/{}", c.provider, c.model))
            .collect();
        assert!(ids.contains(&"openai/gpt-4o".to_string()), "{ids:?}");
        assert!(
            !ids.iter().any(|id| id.starts_with("groq/")),
            "disabled step stays out: {ids:?}"
        );
        assert!(
            state.combos.list().iter().all(|c| c.name != "draft"),
            "dry-run must not persist the draft"
        );
        let reasons = combo_step_skip_reasons(&state, &draft, &candidates);
        let reason_for = |target: &str| {
            reasons
                .iter()
                .find(|r| r.target == target)
                .map(|r| r.reason.clone())
        };
        assert!(
            reason_for("groq/llama-3.1-8b-instant").is_some_and(|r| r.contains("disabled")),
            "{reasons:?}"
        );
        assert!(
            reason_for("draft").is_some_and(|r| r.contains("self-reference")),
            "{reasons:?}"
        );
        assert!(
            reason_for("no-such-provider/model").is_some_and(|r| r.contains("unknown")),
            "{reasons:?}"
        );
        for known in ["known-nested", "combo/known-nested"] {
            assert!(
                !reason_for(known).is_some_and(|r| r.contains("unknown")),
                "{known} must be a known nested combo: {reasons:?}"
            );
        }
        assert!(
            reason_for("disabled-nested").is_some_and(|r| r.contains("unknown")),
            "disabled-only nested name stays unknown: {reasons:?}"
        );
        assert_eq!(draft.runtime_config().max_retries, 2);
        assert!(!draft.runtime_config().failover_on_429);
    }

    #[test]
    fn nested_combo_cycles_terminate_and_are_skipped() {
        let state = AppState::for_tests(Vec::new(), None);
        // a → b → a, plus a plain tail so the cycle is not the only step.
        managed_combo_unchecked(
            &state,
            "cycle-a",
            vec!["cycle-b".into(), "openai/gpt-4o".into()],
        );
        managed_combo_unchecked(&state, "cycle-b", vec!["cycle-a".into()]);
        let candidates = resolve_candidates(&state, "cycle-a");
        let ids: Vec<String> = candidates.iter().map(|c| c.model.clone()).collect();
        assert_eq!(ids, vec!["gpt-4o".to_string()], "{ids:?}");
    }

    #[test]
    fn nesting_is_bounded_by_max_combo_depth() {
        let state = AppState::for_tests(Vec::new(), None);
        // Depth-4 nesting (d0->d1->d2->d3->d4->leaf) routes: the old
        // depth-3 bound dropped it to model_not_found.
        managed_combo(&state, "d0", vec!["d1".into()]);
        managed_combo(&state, "d1", vec!["d2".into()]);
        managed_combo(&state, "d2", vec!["d3".into()]);
        managed_combo(&state, "d3", vec!["d4".into()]);
        managed_combo(&state, "d4", vec!["openai/gpt-4o".into()]);
        let candidates = resolve_candidates(&state, "d0");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        // Beyond MAX_COMBO_DEPTH still terminates.
        for i in 0..12 {
            managed_combo_unchecked(&state, &format!("x{i}"), vec![format!("x{}", i + 1)]);
        }
        managed_combo_unchecked(&state, "x12", vec!["openai/gpt-4o".into()]);
        assert!(resolve_candidates(&state, "x0").is_empty());
    }

    fn free_model_detection_uses_the_name_only_as_a_fallback() {
        let state = AppState::for_tests(Vec::new(), None);
        // The name rule: a `-free` suffix, a `free-` prefix, or the literal
        // `free`. This is what makes a free lane discoverable at all now that
        // there is no process-wide roster to consult.
        assert!(is_free_model(&state, "openrouter", "some-model-free"));
        assert!(is_free_model(&state, "openrouter", "free-model"));
        assert!(is_free_model(&state, "openrouter", "free"));
        assert!(is_free_name("x-free") && is_free_name("free-x") && is_free_name("Free"));
        // A paid model with no `free` in its name stays paid.
        assert!(!is_free_model(&state, "openrouter", "gpt-5.2"));
        // Provider having a free tier never makes paid models free;
        // catalog-listed :free models are free.
        assert!(!is_free_model(
            &state,
            "openrouter",
            "anthropic/claude-sonnet-4.5"
        ));
        assert!(is_free_model(
            &state,
            "openrouter",
            "nvidia/nemotron-3.5-lightning:free"
        ));
        assert!(!is_free_name("gpt-5.2"));
        // An unknown model for an unknown provider has no catalog verdict, so
        // it is not free by accident.
        assert!(!is_free_model(&state, "no-such-provider", "no-such-model"));
    }

    #[test]
    fn free_verdict_uses_the_merged_catalog_not_the_baseline() {
        // A baseline-free model the operator tombstoned locally is not
        // free, and its `:free` name cannot resurrect it; a free model
        // only the local layer knows counts. The verdict must also see
        // the local file appear after a first ask (stamp-keyed cache).
        let state = AppState::for_tests(Vec::new(), None);
        let model = "nvidia/nemotron-3.5-lightning:free";
        assert!(is_free_model(&state, "openrouter", model));
        assert!(!is_free_model(&state, "localprov", "m1"));
        std::fs::create_dir_all(&state.config.data_dir).unwrap();
        std::fs::write(
            state.config.data_dir.join(crate::free_catalog::LOCAL_FILE),
            format!(
                r#"{{"schemaVersion":1,"providers":[{{"id":"localprov","status":"active","models":[{{"id":"m1","category":"permanent","status":"active"}}]}}],"modelTombstones":["openrouter/{model}"]}}"#
            ),
        )
        .unwrap();
        assert!(
            !is_free_model(&state, "openrouter", model),
            "local tombstone must withdraw the baseline free verdict"
        );
        assert!(is_free_model(&state, "localprov", "m1"));
    }

    #[test]
    fn catalog_verdict_beats_a_free_name_and_deprecated_is_never_free() {
        use crate::model_catalog::{CatalogEntry, ModelCost};
        let entry = |cost: Option<ModelCost>, deprecated: bool| CatalogEntry {
            context_window: 128_000,
            max_output_tokens: 8_000,
            modalities: vec!["text".to_string()],
            reasoning: false,
            reasoning_known: true,
            output_modalities: Vec::new(),
            tool_call: None,
            structured_output: None,
            cost,
            deprecated,
        };
        // A `-free` id the catalog charges for is paid: the name must not
        // smuggle it into the zero-cost chain.
        let paid = entry(Some(ModelCost::priced(1.0, 2.0, None)), false);
        assert!(!free_verdict(Some(&paid), "sneaky-free"));
        // A zero-cost catalog row is free even without `free` in the name.
        let free = entry(Some(ModelCost::FREE), false);
        assert!(free_verdict(Some(&free), "plain-model"));
        // Deprecated wins over both a zero price and a free name.
        let retired_free = entry(Some(ModelCost::FREE), true);
        assert!(!free_verdict(Some(&retired_free), "old-free"));
        let retired_unpriced = entry(None, true);
        assert!(!free_verdict(Some(&retired_unpriced), "old-free"));
        // No pricing verdict (or no row at all): the name decides.
        let unpriced = entry(None, false);
        assert!(free_verdict(Some(&unpriced), "new-free"));
        assert!(!free_verdict(Some(&unpriced), "new-model"));
        assert!(free_verdict(None, "new-free"));
        assert!(!free_verdict(None, "new-model"));
    }

    #[test]
    fn free_pool_ranks_globally_before_the_cap() {
        // The first provider alone fills the cap with narrow models; the
        // widest model sits on a later provider. Per-provider ranking with
        // an early cap return never reached it.
        let mut pool: Vec<(String, String)> = (0..AUTO_FREE_MAX_CANDIDATES)
            .map(|i| ("aaa".to_string(), format!("narrow-{i}-free")))
            .collect();
        pool.push(("zzz".to_string(), "wide-free".to_string()));
        // A duplicate of an existing pair must not take a second slot.
        pool.push(("aaa".to_string(), "narrow-0-free".to_string()));
        let ranked = rank_free_pool(pool, |_, model| {
            if model == "wide-free" {
                (1_000_000, false)
            } else {
                (8_000, false)
            }
        });
        assert_eq!(ranked.len(), AUTO_FREE_MAX_CANDIDATES);
        assert_eq!(
            ranked.first().map(|(p, m)| (p.as_str(), m.as_str())),
            Some(("zzz", "wide-free")),
            "the widest free model leads the chain wherever it lives: {ranked:?}"
        );
        let mut seen = std::collections::BTreeSet::new();
        assert!(
            ranked.iter().all(|pair| seen.insert(pair.clone())),
            "no (provider, model) pair repeats: {ranked:?}"
        );
    }

    #[test]
    fn provider_spec_parsing() {
        let (p, m, w) = parse_provider_spec("openai/gpt-4o=2");
        assert_eq!(p, "openai");
        assert_eq!(m.as_deref(), Some("gpt-4o"));
        assert_eq!(w, 2.0);
        let (p, m, w) = parse_provider_spec("anthropic");
        assert_eq!(p, "anthropic");
        assert!(m.is_none());
        assert_eq!(w, 1.0);
    }

    #[test]
    fn explicit_provider_is_the_only_candidate() {
        // An isolated data dir: the default `for_tests` dir is shared, so a
        // combo persisted by another test (e.g. one whose spec is literally
        // `openai/gpt-4o`) would intercept this request and the explicit
        // provider path would never run.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // credentials: two openai-format providers with keys
        let mut st = state;
        st.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );
        st.config.credentials.insert(
            "groq".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );
        st.config.credentials.insert(
            "anthropic".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );
        let cands = resolve_candidates(&st, "openai/gpt-4o");
        // Explicit provider means explicit: no silent fallback to groq
        // (same wire format, does not advertise the model) or anyone else.
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].provider, "openai");
        assert_eq!(cands[0].model, "gpt-4o");
    }

    #[test]
    fn a_combo_declaring_the_model_never_claims_an_explicit_provider_request() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // Declares `shared-model` and carries both compatible flavours:
        // neither may claim an explicit provider/model request.
        managed_combo(
            &state,
            "sneaky",
            vec![
                "openai-compatible-foo/shared-model".into(),
                "anthropic-compatible-bar/shared-model".into(),
                "openai/shared-model".into(),
            ],
        );
        for request in [
            "groq/shared-model",
            "openai/shared-model",
            "anthropic/shared-model",
        ] {
            let cands = resolve_candidates(&state, request);
            assert_eq!(cands.len(), 1, "{request}: {cands:?}");
            assert_eq!(
                cands[0].provider,
                request.split('/').next().unwrap(),
                "{request}: {cands:?}"
            );
            assert!(cands[0].combo.is_none(), "{request}: {cands:?}");
        }
        // Naming the combo itself still fields it.
        let cands = resolve_candidates(&state, "sneaky");
        assert_eq!(cands.len(), 3, "{cands:?}");
        assert!(cands.iter().all(|c| c.combo.as_deref() == Some("sneaky")));
    }

    #[test]
    fn a_hidden_model_named_directly_fails_instead_of_rerouting() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                custom_kind: None,
                oauth: Default::default(),
                id: "hidden-openai".into(),
                provider: "openai".into(),
                name: "OpenAI".into(),
                api_key: Some("test-key".into()),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["gpt-4o".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: vec!["gpt-4o".into()],
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            })
            .unwrap();
        // Groq advertises the same id and would happily take a reroute.
        state.config.credentials.insert(
            "groq".into(),
            crate::config::ProviderCredentials {
                api_key: Some("test-key".into()),
                model_list: vec!["gpt-4o".into()],
                ..Default::default()
            },
        );
        let cands = resolve_candidates(&state, "openai/gpt-4o");
        assert!(
            cands.is_empty(),
            "hidden direct request must fail, got {cands:?}"
        );
    }

    #[test]
    fn a_local_lane_needs_an_enabled_opt_in_to_be_dialable() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // No connection/credential: explicit ollama and a combo step
        // naming it both resolve to nothing.
        assert!(resolve_candidates(&state, "ollama/llama3").is_empty());
        assert!(resolve_candidates(&state, "lmstudio/llama3").is_empty());
        managed_combo(&state, "local", vec!["ollama/llama3".into()]);
        assert!(resolve_candidates(&state, "local").is_empty());

        // A disabled credential is not an opt-in, key or not.
        state.config.credentials.insert(
            "ollama".into(),
            crate::config::ProviderCredentials {
                api_key: Some("test-key".into()),
                enabled: Some(false),
                ..Default::default()
            },
        );
        assert!(resolve_candidates(&state, "ollama/llama3").is_empty());
        assert!(resolve_candidates(&state, "local").is_empty());

        // An enabled credential opts the lane in (no key needed locally).
        state.config.credentials.insert(
            "ollama".into(),
            crate::config::ProviderCredentials {
                enabled: Some(true),
                ..Default::default()
            },
        );
        let cands = resolve_candidates(&state, "ollama/llama3");
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].provider, "ollama");
        let cands = resolve_candidates(&state, "local");
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].provider, "ollama");
    }

    #[test]
    fn combo_matches_and_orders() {
        let combo = ComboConfig {
            name: "code".into(),
            strategy: Some("priority".into()),
            providers: vec!["anthropic/claude-sonnet-4-5".into(), "openai/gpt-4o".into()],
            models: vec!["claude-sonnet-4-5".into()],
            ..Default::default()
        };
        let mut st = AppState::for_tests(vec![combo], None);
        st.config
            .credentials
            .insert("anthropic".into(), Default::default());
        st.config
            .credentials
            .insert("openai".into(), Default::default());
        // A bare model claim only serves that model: the combo's
        // gpt-4o sibling must not answer a claude-sonnet-4-5 request.
        let cands = resolve_candidates(&st, "claude-sonnet-4-5");
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].provider, "anthropic");
        assert_eq!(cands[0].combo.as_deref(), Some("code"));
        // Naming the combo keeps the full declared chain, in order.
        let cands = resolve_candidates(&st, "combo/code");
        assert_eq!(cands.len(), 2, "{cands:?}");
        assert_eq!(cands[0].provider, "anthropic");
        assert_eq!(cands[1].provider, "openai");
    }

    #[test]
    fn bare_model_uses_advertising_providers() {
        let mut st = AppState::for_tests(Vec::new(), None);
        st.config.credentials.insert(
            "deepseek".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                model_list: vec!["deepseek-chat".into(), "custom-model-x".into()],
                ..Default::default()
            },
        );
        // a bare model with no known prefix that only deepseek advertises
        let cands = resolve_candidates(&st, "custom-model-x");
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].provider, "deepseek");
        assert_eq!(cands[0].model, "custom-model-x");
    }

    #[test]
    fn combo_skips_hidden_fallback_models() {
        let dir = tempfile::tempdir().unwrap();
        let combo = ComboConfig {
            name: "code".into(),
            strategy: Some("priority".into()),
            providers: vec!["openai/gpt-4o".into(), "groq/gpt-4o".into()],
            models: vec![],
            ..Default::default()
        };
        let mut st = AppState::for_tests(vec![combo], Some(dir.path().to_path_buf()));
        st.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k-openai".into()),
                ..Default::default()
            },
        );
        st.config.credentials.insert(
            "groq".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k-groq".into()),
                ..Default::default()
            },
        );
        st.provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                custom_kind: None,
                oauth: Default::default(),
                id: "hidden-openai-model".into(),
                provider: "openai".into(),
                name: "OpenAI".into(),
                api_key: Some("k-openai".into()),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["gpt-4o".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: vec!["gpt-4o".into()],
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            })
            .unwrap();

        let cands = resolve_candidates(&st, "code");
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].provider, "groq");
        assert_eq!(cands[0].position, 0);
    }

    /// A request that *names* a combo must be served by that combo, even when an
    /// earlier-stored combo could field the same request. The remote gateway
    /// lost this: a key granted only `deepseek-v4.1-flash` was answered by
    /// `coding-free` — the fallback order's first combo that both declared the
    /// model id on a same-lane provider and carried an `openai-compatible-*`
    /// member — so the request reached a chain its allow list never covered.
    #[test]
    fn a_named_combo_outranks_one_that_merely_declares_the_same_model() {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        // The live-gateway shape: a same-lane member carries the model id (so
        // `named_lane` holds) and an `openai-compatible-*` member is present.
        managed_combo_with_strategy(
            &state,
            "coding-free",
            "round-robin",
            vec![
                "opencode-go/deepseek-v4.1-flash".into(),
                "openai-compatible-omniroute-server/oversea-free".into(),
            ],
        );
        managed_combo_with_strategy(
            &state,
            "deepseek-v4.1-flash",
            "round-robin",
            vec!["command-code/deepseek/deepseek-v4.1-flash".into()],
        );

        let cands = resolve_candidates(&state, "deepseek-v4.1-flash");
        let combos: Vec<_> = cands.iter().filter_map(|c| c.combo.as_deref()).collect();
        assert_eq!(combos, vec!["deepseek-v4.1-flash"], "{cands:?}");
        assert!(
            !cands
                .iter()
                .any(|c| c.provider.starts_with("openai-compatible-")),
            "the declaring combo's members must not become reachable: {cands:?}"
        );
    }

    /// The named combo owns the request even when it fields nothing: a combo
    /// whose members are all hidden must fail the request, not hand it to a
    /// combo that merely declares the model id (that substitute would bypass
    /// the key's allow list, which was checked against the requested name). A
    /// nameless shell (no providers at all) is unfinished, not a claim, so it
    /// must not veto the bare-model resolution either.
    #[test]
    fn an_unservable_named_combo_fails_instead_of_falling_back() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        managed_combo_with_strategy(
            &state,
            "glm-5.3-flash",
            "round-robin",
            vec!["openai/glm-5.3-flash".into()],
        );
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                free_lane_account: false,
                custom_kind: None,
                oauth: Default::default(),
                id: "hidden-glm".into(),
                provider: "openai".into(),
                name: "OpenAI".into(),
                api_key: Some("k".into()),
                base_url: None,
                api_type: None,
                force_responses_upstream: None,
                chat_path: None,
                search_provider: None,
                account_id: None,
                proxy_url: None,
                model_list: vec!["glm-5.3-flash".into()],
                synced_models: Vec::new(),
                model_metadata: std::collections::HashMap::new(),
                synced_at_ms: 0,
                hidden_models: vec!["glm-5.3-flash".into()],
                enabled: true,
                priority: None,
                created_at_ms: 0,
                requires_plain_string_content: false,
                allow_internal: None,
                allow_internal_inferred: false,
                allow_internal_token_url: false,
            })
            .unwrap();
        state.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );
        managed_combo_with_strategy(
            &state,
            "coding-free",
            "priority",
            vec![
                "opencode-go/glm-5.3-flash".into(),
                "openai-compatible-omniroute-server/oversea-free".into(),
            ],
        );

        let cands = resolve_candidates(&state, "glm-5.3-flash");
        assert!(cands.is_empty(), "expected no candidates, got {cands:?}");
    }

    /// A nameless shell (no providers, no models) is an unfinished combo: it
    /// must not swallow the bare-model resolution that a healthy model needs.
    #[test]
    fn a_nameless_shell_does_not_veto_the_bare_model() {
        let dir = tempfile::tempdir().unwrap();
        let combo = ComboConfig {
            name: "gpt-4o-mini".into(),
            strategy: Some("priority".into()),
            providers: vec![],
            models: vec![],
            ..Default::default()
        };
        let mut state = AppState::for_tests(vec![combo], Some(dir.path().to_path_buf()));
        state.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );

        let cands = resolve_candidates(&state, "gpt-4o-mini");
        assert!(
            !cands.is_empty(),
            "the bare model must still resolve: {cands:?}"
        );
    }

    /// A models-only combo (providers empty) can never field a request —
    /// `candidates_for_combo` refuses provider-less combos — so it must not
    /// count as a claim either: otherwise it would 404 the bare model forever,
    /// because such a definition cannot grow into serving one.
    #[test]
    fn a_models_only_combo_does_not_veto_the_bare_model() {
        let dir = tempfile::tempdir().unwrap();
        let combo = ComboConfig {
            name: "gpt-4o-mini".into(),
            strategy: Some("priority".into()),
            providers: vec![],
            models: vec!["gpt-4o-mini".into()],
            ..Default::default()
        };
        let mut state = AppState::for_tests(vec![combo], Some(dir.path().to_path_buf()));
        state.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                ..Default::default()
            },
        );

        let cands = resolve_candidates(&state, "gpt-4o-mini");
        assert!(
            !cands.is_empty(),
            "the bare model must still resolve: {cands:?}"
        );
    }

    /// Naming a combo must outrank a *declaring* combo even across storages:
    /// config combos are matched after managed ones, but a config combo named by
    /// the request still wins over a managed combo that merely lists the model.
    #[test]
    fn a_named_config_combo_outranks_a_declaring_managed_one() {
        let dir = tempfile::tempdir().unwrap();
        let combo = ComboConfig {
            name: "custom-model-x".into(),
            strategy: Some("priority".into()),
            providers: vec!["groq/custom-model-x".into()],
            models: vec![],
            ..Default::default()
        };
        let state = AppState::for_tests(vec![combo], Some(dir.path().to_path_buf()));
        managed_combo_with_strategy(
            &state,
            "shared",
            "priority",
            vec!["openai/custom-model-x".into()],
        );

        let cands = resolve_candidates(&state, "custom-model-x");
        assert_eq!(cands.len(), 1, "{cands:?}");
        assert_eq!(cands[0].provider, "groq");
        assert_eq!(cands[0].combo.as_deref(), Some("custom-model-x"));
    }

    #[test]
    fn bare_model_is_never_served_a_combo_sibling() {
        // Live regression: combo rr2 declares mock-a+mock-b; a bare
        // `mock-b` request was served mock-a by round-robin.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        managed_combo_with_strategy(
            &state,
            "rr2",
            "round-robin",
            vec!["groq/mock-a".into(), "groq/mock-b".into()],
        );
        for _ in 0..6 {
            let cands = resolve_candidates(&state, "mock-b");
            assert!(!cands.is_empty(), "bare mock-b must resolve");
            assert!(
                cands.iter().all(|c| c.model == "mock-b"),
                "bare mock-b served a sibling: {cands:?}"
            );
        }
        // Naming the combo keeps the full chain.
        let named = resolve_candidates(&state, "combo/rr2");
        assert_eq!(named.len(), 2, "{named:?}");
    }
}

#[cfg(test)]
mod preview_guard_tests {
    use super::*;

    pub(super) fn cand(p: &str) -> Candidate {
        Candidate {
            provider: p.to_string(),
            model: "m".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: None,
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        }
    }

    /// D4: ordering has side effects. A dashboard read must not move the
    /// round-robin cursor — otherwise opening the health page changes where
    /// the next real request starts.
    #[test]
    fn a_preview_read_does_not_advance_the_round_robin_cursor() {
        let state = AppState::for_tests(Vec::new(), None);
        // Unique candidate names => a cursor key no other test touches.
        // Summing every counter raced parallel tests advancing their own
        // cursors (explore counters included) and flaked this assert.
        let cands = || {
            vec![
                cand("preview-guard-a"),
                cand("preview-guard-b"),
                cand("preview-guard-c"),
            ]
        };
        let cursor = || {
            RR_COUNTERS
                .get()
                .map(|c| {
                    c.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get("preview-guard-a/m,preview-guard-b/m,preview-guard-c/m")
                        .copied()
                        .unwrap_or(0)
                })
                .unwrap_or(0)
        };

        let before = cursor();
        for _ in 0..5 {
            let _guard = PreviewGuard::enter();
            let _ = order_candidates(&state, "round-robin", cands());
        }
        assert_eq!(cursor(), before, "a preview read advanced the cursor");

        // A real dispatch still advances it.
        let _ = order_candidates(&state, "round-robin", cands());
        assert!(
            cursor() > before,
            "a real dispatch no longer advances the cursor"
        );

        // And the guard restores itself: nested guards must not leak.
        {
            let _outer = PreviewGuard::enter();
            assert!(preview_only(), "guard did not activate");
        }
        assert!(!preview_only(), "guard did not restore");
    }

    /// The displayed chain stays stable across reads instead of reshuffling.
    #[test]
    fn a_preview_read_is_stable_for_random_strategies() {
        let state = AppState::for_tests(Vec::new(), None);
        let order = |strategy: &str| {
            let _guard = PreviewGuard::enter();
            order_candidates(
                &state,
                strategy,
                vec![cand("a"), cand("b"), cand("c"), cand("d")],
            )
            .iter()
            .map(|c| c.provider.clone())
            .collect::<Vec<_>>()
        };
        for strategy in ["round-robin", "random", "p2c", "weighted"] {
            let first = order(strategy);
            for _ in 0..8 {
                assert_eq!(
                    order(strategy),
                    first,
                    "{strategy} was not stable under preview"
                );
            }
        }
    }
}

#[cfg(test)]
mod target_metadata_tests {
    use super::*;

    fn target(t: &str) -> ComboTarget {
        ComboTarget {
            target: t.to_string(),
            enabled: true,
            ..Default::default()
        }
    }

    /// steps.ts@v3.8.55 — the dashboard step now carries weight, label and the
    /// quota-only gate, and all three survive expansion into candidates.
    #[test]
    fn a_dashboard_step_carries_its_metadata_into_candidates() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs = vec!["alpha/m".to_string(), "beta/m=2".to_string()];
        let targets = vec![
            ComboTarget {
                weight: 5.0,
                label: Some("backup".into()),
                hidden: true,
                fallback_only_on_quota_exhaustion: true,
                ..target("alpha/m")
            },
            // No weight on the step: the `=2` suffix still decides.
            target("beta/m"),
        ];
        let mut chain = vec!["c".to_string()];
        let out: Vec<Candidate> = expand_groups(
            &state, &specs, &targets, "m", 0, &mut chain, "c", None, None, None,
        )
        .0
        .into_iter()
        .flat_map(|group| group.candidates)
        .collect();

        assert_eq!(out.len(), 2);
        assert_eq!(out[0].weight, 5.0);
        assert_eq!(out[0].label.as_deref(), Some("backup"));
        assert!(out[0].hidden && out[0].quota_only);
        assert_eq!(out[1].weight, 2.0);
        assert!(!out[1].hidden && !out[1].quota_only);
        assert!(out[1].label.is_none());
    }

    /// targetSchedule.ts@v3.8.55 — a step outside its active hours is dropped
    /// for this request while its siblings keep serving.
    #[test]
    fn a_step_outside_its_active_hours_is_dropped() {
        let state = AppState::for_tests(Vec::new(), None);
        let now = crate::router::schedule::now_unix();
        let clock = crate::router::schedule::local_clock("UTC", now).expect("UTC must resolve");
        // A window that contains "now" and one that cannot: they differ by day.
        let open = crate::router::schedule::TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![crate::router::schedule::ScheduleWindow {
                days: vec![crate::router::schedule::COMBO_SCHEDULE_DAYS[clock.day].to_string()],
                start: "00:00".to_string(),
                end: "24:00".to_string(),
            }],
        };
        let closed = crate::router::schedule::TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![crate::router::schedule::ScheduleWindow {
                days: vec![
                    crate::router::schedule::COMBO_SCHEDULE_DAYS[(clock.day + 3) % 7].to_string(),
                ],
                start: "00:00".to_string(),
                end: "24:00".to_string(),
            }],
        };
        assert!(open.is_active_at(now) && !closed.is_active_at(now));

        let specs = vec!["alpha/m".to_string(), "beta/m".to_string()];
        let targets = vec![
            ComboTarget {
                schedule: Some(closed),
                ..target("alpha/m")
            },
            ComboTarget {
                schedule: Some(open),
                ..target("beta/m")
            },
        ];
        let mut chain = vec!["c".to_string()];
        let out: Vec<Candidate> = expand_groups(
            &state, &specs, &targets, "m", 0, &mut chain, "c", None, None, None,
        )
        .0
        .into_iter()
        .flat_map(|group| group.candidates)
        .collect();
        assert_eq!(out.len(), 1, "only the open step may serve: {out:?}");
        assert_eq!(out[0].provider, "beta");
    }

    /// Duplicate targets keep their own positional metadata: the second
    /// `alpha/m` step's pin/label/weight must not collapse onto the first.
    /// A disabled duplicate in between must not consume metadata either.
    #[test]
    fn duplicate_steps_keep_positional_metadata() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs = vec!["alpha/m".to_string(), "alpha/m".to_string()];
        let targets = vec![
            ComboTarget {
                weight: 1.0,
                label: Some("first".into()),
                connection_id: Some("conn-1".into()),
                ..target("alpha/m")
            },
            ComboTarget {
                enabled: false,
                label: Some("disabled".into()),
                connection_id: Some("conn-disabled".into()),
                ..target("alpha/m")
            },
            ComboTarget {
                weight: 7.0,
                label: Some("second".into()),
                allowed_connection_ids: vec!["conn-2".into(), "conn-3".into()],
                fallback_only_on_quota_exhaustion: true,
                ..target("alpha/m")
            },
        ];
        let mut chain = vec!["c".to_string()];
        let out: Vec<Candidate> = expand_groups(
            &state, &specs, &targets, "m", 0, &mut chain, "c", None, None, None,
        )
        .0
        .into_iter()
        .flat_map(|group| group.candidates)
        .collect();
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].label.as_deref(), Some("first"));
        assert_eq!(out[0].pinned_connection_id.as_deref(), Some("conn-1"));
        assert_eq!(out[0].weight, 1.0);
        assert_eq!(out[1].label.as_deref(), Some("second"));
        assert!(out[1].pinned_connection_id.is_none());
        assert_eq!(out[1].allowed_connection_ids, ["conn-2", "conn-3"]);
        assert_eq!(out[1].weight, 7.0);
        assert!(out[1].quota_only);
    }

    /// Without structured targets every existing combo keeps its spec-only shape.
    #[test]
    fn a_legacy_spec_only_combo_carries_no_metadata() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs = vec!["alpha/m=3".to_string()];
        let mut chain = vec!["c".to_string()];
        let out: Vec<Candidate> = expand_groups(
            &state,
            &specs,
            &[],
            "m",
            0,
            &mut chain,
            "c",
            None,
            None,
            None,
        )
        .0
        .into_iter()
        .flat_map(|group| group.candidates)
        .collect();

        assert_eq!(out.len(), 1);
        assert_eq!(out[0].weight, 3.0);
        assert!(out[0].label.is_none());
        assert!(!out[0].hidden && !out[0].quota_only);
    }

    #[test]
    fn decision_features_survive_large_non_ascii_prompt() {
        // >64KiB of multi-byte text used to panic on the sample slice.
        let body = serde_json::json!({
            "messages": [{"role": "user", "content": "é".repeat(40_000)}]
        });
        let features = request_features(&body, None, None);
        assert!(features.non_latin_script || !features.code);
    }

    #[test]
    fn round_robin_cursors_are_per_combo() {
        let state = AppState::for_tests(Vec::new(), None);
        super::tests::managed_combo_with_strategy(
            &state,
            "rr-a",
            "round-robin",
            vec!["openai/m1".into(), "openai/m2".into()],
        );
        super::tests::managed_combo_with_strategy(
            &state,
            "rr-b",
            "round-robin",
            vec!["openai/m3".into(), "openai/m4".into()],
        );
        let mut a_heads = Vec::new();
        let mut b_heads = Vec::new();
        for _ in 0..4 {
            a_heads.push(resolve_candidates(&state, "rr-a")[0].model.clone());
            b_heads.push(resolve_candidates(&state, "rr-b")[0].model.clone());
        }
        assert!(
            a_heads.contains(&"m1".to_string()) && a_heads.contains(&"m2".to_string()),
            "{a_heads:?}"
        );
        assert!(
            b_heads.contains(&"m3".to_string()) && b_heads.contains(&"m4".to_string()),
            "{b_heads:?}"
        );
    }

    #[test]
    fn combo_expansion_is_capped_and_deduped() {
        let state = AppState::for_tests(Vec::new(), None);
        // Branching: 20 x 20 leaves would be 400 candidates uncapped.
        let leaves: Vec<String> = (0..20).map(|i| format!("openai/leaf-{i}")).collect();
        super::tests::managed_combo(&state, "branch-leaf", leaves);
        super::tests::managed_combo(&state, "branch-top", vec!["branch-leaf".to_string(); 20]);
        let candidates = resolve_candidates(&state, "branch-top");
        assert!(
            candidates.len() <= MAX_EXPANDED_CANDIDATES,
            "expansion cap: {}",
            candidates.len()
        );
        // Exact duplicate steps collapse to one candidate.
        super::tests::managed_combo(
            &state,
            "dupes",
            vec!["openai/m1".into(), "openai/m1".into(), "openai/m2".into()],
        );
        let dupes = resolve_candidates(&state, "dupes");
        assert_eq!(dupes.len(), 2, "{dupes:?}");
    }

    #[test]
    fn weighted_zero_weight_is_never_picked_and_bad_weights_sanitize() {
        assert_eq!(parse_provider_spec("openai/m=inf").2, 1.0);
        assert_eq!(parse_provider_spec("openai/m=-5").2, 1.0);
        assert_eq!(parse_provider_spec("openai/m=0").2, 0.0);
        let state = AppState::for_tests(Vec::new(), None);
        let mut zero = super::preview_guard_tests::cand("zero");
        zero.weight = 0.0;
        let mut one = super::preview_guard_tests::cand("one");
        one.weight = 1.0;
        for _ in 0..50 {
            let out = order_candidates(&state, "weighted", vec![zero.clone(), one.clone()]);
            assert_eq!(out[0].provider, "one");
        }
        // Stored huge weights: sum overflowed to inf and the last
        // candidate took every draw. Normalized, both lead sometimes.
        let mut huge_a = super::preview_guard_tests::cand("huge-a");
        huge_a.weight = 1e308;
        let mut huge_b = super::preview_guard_tests::cand("huge-b");
        huge_b.weight = 1e308;
        let mut heads = std::collections::HashSet::new();
        for _ in 0..50 {
            heads.insert(
                order_candidates(&state, "weighted", vec![huge_a.clone(), huge_b.clone()])[0]
                    .provider
                    .clone(),
            );
        }
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert_eq!(parse_provider_spec("openai/m=1e308").2, 100.0);
    }

    #[test]
    fn round_robin_nonpositive_weight_never_leads() {
        let state = AppState::for_tests(Vec::new(), None);
        let mut zero = super::preview_guard_tests::cand("rr-zero");
        zero.weight = 0.0;
        let mut negative = super::preview_guard_tests::cand("rr-negative");
        negative.weight = -5.0;
        let mut nan = super::preview_guard_tests::cand("rr-nan");
        nan.weight = f64::NAN;
        let mut one = super::preview_guard_tests::cand("rr-one");
        one.weight = 1.0;
        for _ in 0..12 {
            let out = order_candidates(
                &state,
                "round-robin",
                vec![zero.clone(), negative.clone(), nan.clone(), one.clone()],
            );
            assert_eq!(out[0].provider, "rr-one", "{out:?}");
            assert_eq!(out.len(), 4, "non-positive members stay as failover tail");
        }
        // All non-positive: no share declared anywhere, so rotation
        // stays equal instead of freezing on the head.
        let mut heads = std::collections::HashSet::new();
        for _ in 0..4 {
            heads.insert(
                order_candidates(&state, "round-robin", vec![zero.clone(), negative.clone()])[0]
                    .provider
                    .clone(),
            );
        }
        assert_eq!(heads.len(), 2, "{heads:?}");
        // Interleaved: rotation alone left the no-share member
        // mid-chain, ahead of a positive member on failover.
        let mut two = super::preview_guard_tests::cand("rr-two");
        two.weight = 1.0;
        let mut inf = super::preview_guard_tests::cand("rr-inf");
        inf.weight = f64::INFINITY;
        for _ in 0..12 {
            let out = order_candidates(
                &state,
                "round-robin",
                vec![one.clone(), zero.clone(), inf.clone(), two.clone()],
            );
            assert!(
                ["rr-one", "rr-two"].contains(&out[0].provider.as_str()),
                "{out:?}"
            );
            assert_eq!(out[2].provider, "rr-zero", "{out:?}");
            assert_eq!(out[3].provider, "rr-inf", "{out:?}");
        }
        // Locked roster blocks bypass slots: a zero-weight locked
        // member must not head the chain, and a lone unlocked
        // zero beside a locked positive must not either. Same
        // for the weighted draw.
        let mut locked_zero = zero.clone();
        locked_zero.order_locked = true;
        let mut locked_one = one.clone();
        locked_one.order_locked = true;
        for strategy in ["round-robin", "weighted"] {
            for _ in 0..12 {
                let out = order_candidates(
                    &state,
                    strategy,
                    vec![locked_zero.clone(), one.clone()],
                );
                assert_eq!(out[0].provider, "rr-one", "{strategy} {out:?}");
                assert_eq!(out[1].provider, "rr-zero", "{strategy} {out:?}");
                let out = order_candidates(
                    &state,
                    strategy,
                    vec![zero.clone(), locked_one.clone()],
                );
                assert_eq!(out[0].provider, "rr-one", "{strategy} {out:?}");
                assert_eq!(out[1].provider, "rr-zero", "{strategy} {out:?}");
            }
        }
    }

    #[test]
    fn free_name_covers_colon_and_slash_spellings() {
        assert!(is_free_name("vendor/model:free"));
        assert!(is_free_name("vendor/model/free"));
    }
}

#[cfg(test)]
mod expansion_budget_tests {
    use super::*;
    use crate::config::ComboConfig;

    fn seed(state: &AppState, name: &str, providers: Vec<String>, targets: Vec<ComboTarget>) {
        seed_id(state, &format!("combo_test_{name}"), name, providers, targets);
    }

    fn seed_id(
        state: &AppState,
        id: &str,
        name: &str,
        providers: Vec<String>,
        targets: Vec<ComboTarget>,
    ) {
        state.combos.seed_unchecked_for_tests(ManagedCombo {
            id: id.to_string(),
            name: name.to_string(),
            strategy: Some("priority".into()),
            providers,
            models: vec![],
            targets,
            enabled: true,
            ..Default::default()
        });
    }

    fn seed_declaring(
        state: &AppState,
        name: &str,
        providers: Vec<String>,
        models: Vec<String>,
    ) {
        state.combos.seed_unchecked_for_tests(ManagedCombo {
            id: format!("combo_test_{name}"),
            name: name.to_string(),
            strategy: Some("priority".into()),
            providers,
            models,
            targets: vec![],
            enabled: true,
            ..Default::default()
        });
    }

    fn dispatch(
        state: &AppState,
        specs: &[String],
        visit_limit: usize,
    ) -> (Vec<StepGroup>, ExpansionCtx) {
        let mut ctx = ExpansionCtx::new(visit_limit);
        let mut chain = vec!["top".to_string()];
        let groups = expand_groups_budgeted(
            state,
            specs,
            &[],
            "m",
            0,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        );
        (groups, ctx)
    }

    fn flat(groups: Vec<StepGroup>) -> Vec<Candidate> {
        groups
            .into_iter()
            .flat_map(|group| group.candidates)
            .collect()
    }

    fn configured(
        state: &AppState,
        specs: &[String],
        visit_limit: usize,
    ) -> (ConfiguredMembers, ExpansionCtx) {
        let mut ctx = ExpansionCtx::new(visit_limit);
        let mut out = ConfiguredMembers {
            members: Vec::new(),
            unprovable: false,
            seen: std::collections::HashSet::new(),
        };
        let mut chain = vec!["top".to_string()];
        expand_configured(
            state,
            &mut specs.iter().map(|spec| spec.as_str()),
            "top",
            0,
            &mut chain,
            &mut out,
            &mut ctx,
        );
        (out, ctx)
    }

    fn repeat(spec: &str, n: usize) -> Vec<String> {
        vec![spec.to_string(); n]
    }

    /// The depth-blocked diamond: every level names the next eight
    /// times, the real leaf sits past the depth cap, so dispatch
    /// materialises nothing to charge the candidate cap against.
    /// Pre-fix this was ~8^8 spec iterations; the visit budget stops
    /// it at the constant and truncation is honest. Configured denies
    /// via `unprovable`.
    #[test]
    fn depth_blocked_diamond_is_visit_bounded_in_both_expanders() {
        let state = AppState::for_tests(Vec::new(), None);
        for level in 0..9 {
            seed(
                &state,
                &format!("dag-l{level}"),
                repeat(&format!("dag-l{}", level + 1), 8),
                vec![],
            );
        }
        seed(&state, "dag-l9", repeat("openai/leaf", 8), vec![]);

        let (groups, ctx) = dispatch(&state, &repeat("dag-l1", 8), MAX_EXPANSION_VISITS);
        assert!(groups.is_empty(), "{groups:?}");
        assert!(ctx.truncated, "visit exhaustion must be honest");
        assert!(
            ctx.visits_used <= MAX_EXPANSION_VISITS,
            "visits {} over budget",
            ctx.visits_used
        );
        assert!(resolve_candidates(&state, "dag-l0").is_empty());

        let members = configured_members(&state, "dag-l0").expect("named combo");
        assert!(members.unprovable, "configured diamond must deny");
    }

    /// Root attempts share one visit budget per request: a fresh
    /// budget per root let N planted diamond roots (named mirrors
    /// or bare-model claimants) burn N budgets and N store
    /// snapshots before a healthy root was reached. Exhaustion
    /// fails closed for later roots; a small empty root ahead of a
    /// healthy one still serves.
    #[test]
    fn root_attempts_share_one_visit_budget() {
        // Small empty claimant first: healthy claimant still serves.
        let state = AppState::for_tests(Vec::new(), None);
        seed_declaring(
            &state,
            "empty-root",
            vec!["nosuch/m".into()],
            vec!["claimed-model".into()],
        );
        seed_declaring(
            &state,
            "healthy-root",
            vec!["openai/claimed-model".into()],
            vec!["claimed-model".into()],
        );
        let candidates = resolve_candidates(&state, "claimed-model");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].provider, "openai");
        assert!(!candidates[0].expansion_truncated);

        // Diamond claimants burn the shared budget: the healthy
        // claimant behind them is never reached (pre-fix each root
        // got a fresh budget and the healthy root served).
        let state = AppState::for_tests(Vec::new(), None);
        for level in 0..9 {
            seed(
                &state,
                &format!("dag-l{level}"),
                repeat(&format!("dag-l{}", level + 1), 8),
                vec![],
            );
        }
        seed(&state, "dag-l9", repeat("openai/leaf", 8), vec![]);
        for i in 0..4 {
            seed_declaring(
                &state,
                &format!("diamond-root-{i}"),
                repeat("dag-l1", 8),
                vec!["claimed-model".into()],
            );
        }
        seed_declaring(
            &state,
            "healthy-root",
            vec!["openai/claimed-model".into()],
            vec!["claimed-model".into()],
        );
        assert!(
            resolve_candidates(&state, "claimed-model").is_empty(),
            "shared budget exhausted by diamond roots must fail closed"
        );

        // Same for named mirrors: diamond mirror first, healthy
        // mirror behind it.
        seed_id(
            &state,
            "combo_test_dup_diamond",
            "dup",
            repeat("dag-l1", 8),
            vec![],
        );
        seed_id(
            &state,
            "combo_test_dup_healthy",
            "dup",
            vec!["openai/leaf".into()],
            vec![],
        );
        assert!(
            resolve_candidates(&state, "dup").is_empty(),
            "shared budget exhausted by diamond mirror must fail closed"
        );
    }

    /// One empty-yield variant per free-`continue` family: charging
    /// precedes every skip, so each is bounded by the same budget
    /// instead of each family needing its own patch.
    #[test]
    fn empty_yield_families_are_visit_bounded() {
        // Schedule-inactive nested steps.
        let state = AppState::for_tests(Vec::new(), None);
        let now = crate::router::schedule::now_unix();
        let clock = crate::router::schedule::local_clock("UTC", now).expect("UTC must resolve");
        let closed = crate::router::schedule::TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![crate::router::schedule::ScheduleWindow {
                days: vec![crate::router::schedule::COMBO_SCHEDULE_DAYS[(clock.day + 3) % 7]
                    .to_string()],
                start: "00:00".to_string(),
                end: "24:00".to_string(),
            }],
        };
        assert!(!closed.is_active_at(now));
        seed(
            &state,
            "scheduled-inner",
            repeat("openai/m", 4),
            (0..4)
                .map(|_| ComboTarget {
                    target: "openai/m".into(),
                    enabled: true,
                    schedule: Some(closed.clone()),
                    ..Default::default()
                })
                .collect(),
        );
        let (groups, ctx) = dispatch(&state, &repeat("scheduled-inner", 100), 40);
        assert!(groups.is_empty() && ctx.truncated && ctx.visits_used <= 40);

        // Local-lane leaves with no opt-in.
        let state = AppState::for_tests(Vec::new(), None);
        seed(&state, "local-inner", repeat("ollama/m", 4), vec![]);
        let (groups, ctx) = dispatch(&state, &repeat("local-inner", 100), 40);
        assert!(groups.is_empty() && ctx.truncated && ctx.visits_used <= 40);

        // Sibling cycle re-references.
        let state = AppState::for_tests(Vec::new(), None);
        seed(&state, "cyc-a", repeat("cyc-b", 4), vec![]);
        seed(&state, "cyc-b", repeat("cyc-a", 4), vec![]);
        let (groups, ctx) = dispatch(&state, &repeat("cyc-a", 100), 60);
        assert!(groups.is_empty() && ctx.truncated && ctx.visits_used <= 60);
        let members = configured_members(&state, "cyc-a").expect("named combo");
        assert!(members.unprovable, "configured cycle must deny");

        // Empty inner combos, both expanders.
        let state = AppState::for_tests(Vec::new(), None);
        seed(&state, "empty-inner", vec![], vec![]);
        let (groups, ctx) = dispatch(&state, &repeat("empty-inner", 100), 40);
        assert!(groups.is_empty() && ctx.truncated && ctx.visits_used <= 40);
        let (out, ctx) = configured(&state, &repeat("empty-inner", 100), 40);
        assert!(out.members.is_empty() && out.unprovable && ctx.visits_used <= 40);
    }

    /// Configured union diamond (providers and targets both naming
    /// the next level): `unprovable` returns immediately at every
    /// level, so visits stay a tiny prefix of the full traversal.
    #[test]
    fn configured_union_diamond_early_outs() {
        let state = AppState::for_tests(Vec::new(), None);
        for level in 0..9 {
            let next = format!("union-l{}", level + 1);
            seed(
                &state,
                &format!("union-l{level}"),
                vec![next.clone()],
                vec![ComboTarget {
                    target: next,
                    enabled: true,
                    ..Default::default()
                }],
            );
        }
        seed(
            &state,
            "union-l9",
            vec!["openai/leaf".into()],
            vec![ComboTarget {
                target: "openai/leaf".into(),
                enabled: true,
                ..Default::default()
            }],
        );
        let (out, ctx) = configured(&state, &["union-l1".to_string()], MAX_EXPANSION_VISITS);
        assert!(out.unprovable);
        assert!(
            ctx.visits_used <= 20,
            "early-out must not walk the diamond: {} visits",
            ctx.visits_used
        );
        let members = configured_members(&state, "union-l0").expect("named combo");
        assert!(members.unprovable);
    }

    fn auto_state() -> AppState {
        let mut state = AppState::for_tests(Vec::new(), None);
        state.config.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                model_list: vec!["gpt-4o".into()],
                ..Default::default()
            },
        );
        state
    }

    /// Repeated `auto/*` steps share one roster build per expansion,
    /// and per-occurrence weight/label mutation applies to clones:
    /// the second occurrence must not inherit the first's metadata.
    /// The roster scan itself is visit-charged.
    #[test]
    fn auto_roster_is_memoised_and_occurrence_isolated() {
        let state = auto_state();
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let first = ctx.auto_roster(&state, "auto/best");
        assert!(!first.is_empty(), "seeded roster must field a candidate");
        let second = ctx.auto_roster(&state, "auto/best");
        assert!(
            std::rc::Rc::ptr_eq(&first, &second),
            "roster must be built once per expansion"
        );

        let specs = repeat("auto/best", 2);
        let targets = vec![
            ComboTarget {
                target: "auto/best".into(),
                enabled: true,
                weight: 2.0,
                label: Some("first".into()),
                ..Default::default()
            },
            ComboTarget {
                target: "auto/best".into(),
                enabled: true,
                weight: 8.0,
                label: Some("second".into()),
                ..Default::default()
            },
        ];
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        let out = flat(expand_groups_budgeted(
            &state,
            &specs,
            &targets,
            "m",
            0,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        ));
        let roster_len = first.len();
        assert_eq!(out.len(), roster_len * 2, "{out:?}");
        assert!(out[..roster_len]
            .iter()
            .all(|c| c.label.as_deref() == Some("first")));
        assert!(out[roster_len..]
            .iter()
            .all(|c| c.label.as_deref() == Some("second")));
        let ratio = out[roster_len].weight / out[0].weight;
        assert!((ratio - 4.0).abs() < 1e-9, "weights leaked: {out:?}");

        // Scan charging: spec + roster candidate per occurrence.
        let (groups, ctx) = dispatch(&state, &repeat("auto/best", 100), 10);
        assert!(ctx.truncated && ctx.visits_used <= 10);
        assert!(!groups.is_empty());
    }

    /// Benign graphs resolve exactly as before: nested weights
    /// multiply, `combo/<name>` spelling, config-file fallback,
    /// first enabled mirror wins, provider wins over a same-named
    /// combo.
    #[test]
    fn benign_expansion_is_unchanged() {
        let state = AppState::for_tests(
            vec![ComboConfig {
                name: "cfg-inner".into(),
                strategy: Some("priority".into()),
                providers: vec!["groq/cfg-model".into()],
                models: vec![],
                ..Default::default()
            }],
            None,
        );
        seed(
            &state,
            "weighted-inner",
            vec!["openai/a=2".into(), "openai/b".into()],
            vec![],
        );
        seed(
            &state,
            "weighted-top",
            vec!["weighted-inner=3".into(), "combo/cfg-inner".into()],
            vec![],
        );
        let candidates = resolve_candidates(&state, "weighted-top");
        let got: Vec<(&str, &str, f64)> = candidates
            .iter()
            .map(|c| (c.provider.as_str(), c.model.as_str(), c.weight))
            .collect();
        assert_eq!(
            got,
            vec![("openai", "a", 6.0), ("openai", "b", 3.0), ("groq", "cfg-model", 1.0)],
            "{candidates:?}"
        );
        assert!(candidates.iter().all(|c| !c.expansion_truncated));

        // First enabled mirror wins for nested lookup.
        seed_id(
            &state,
            "combo_test_mirror_first",
            "mirror",
            vec!["openai/first".into()],
            vec![],
        );
        seed_id(
            &state,
            "combo_test_mirror_second",
            "mirror",
            vec!["openai/second".into()],
            vec![],
        );
        seed(&state, "mirror-top", vec!["mirror".into()], vec![]);
        let candidates = resolve_candidates(&state, "mirror-top");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].model, "first");

        // A registered provider wins over a same-named combo.
        seed(&state, "openai", vec!["groq/hijack".into()], vec![]);
        seed(
            &state,
            "provider-top",
            vec!["openai/gpt-4o".into()],
            vec![],
        );
        let candidates = resolve_candidates(&state, "provider-top");
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].provider, "openai");
        assert_eq!(candidates[0].model, "gpt-4o");
    }

    /// Legit-large graphs stay under the visit budget: the candidate
    /// cap (not visits) truncates a 1024-step aggregator — the unified
    /// truncation flag is set, but visits used stay far under the
    /// budget — a configured combo at the member cap is provable, and
    /// a shared nested combo referenced by many siblings resolves
    /// fully.
    #[test]
    fn legit_large_graphs_are_not_visit_truncated() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs: Vec<String> = (0..1024).map(|i| format!("openai/m{i}")).collect();
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        let out = flat(groups);
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES);
        assert!(ctx.truncated, "candidate cap truncation must be honest");
        assert!(
            ctx.visits_used < MAX_EXPANSION_VISITS,
            "candidate cap, not visits, truncated: {} visits",
            ctx.visits_used
        );
        assert!(out.iter().any(|c| c.expansion_truncated));

        seed(
            &state,
            "at-cap",
            (0..MAX_CONFIGURED_MEMBERS)
                .map(|i| format!("openai/m{i}"))
                .collect(),
            vec![],
        );
        let members = configured_members(&state, "at-cap").expect("named combo");
        assert_eq!(members.members.len(), MAX_CONFIGURED_MEMBERS);
        assert!(!members.unprovable);

        seed(
            &state,
            "shared-inner",
            (0..4).map(|i| format!("openai/s{i}")).collect(),
            vec![],
        );
        let (groups, ctx) = dispatch(&state, &repeat("shared-inner", 50), MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), 200);
        assert!(!ctx.truncated);
        let (out, _ctx) = configured(&state, &repeat("shared-inner", 50), MAX_EXPANSION_VISITS);
        // Configured members are distinct (provider, model) pairs:
        // 50 occurrences of the same 4 members prove 4 members.
        assert_eq!(out.members.len(), 4);
        assert!(!out.unprovable);
    }

    /// Duplicate configured members count once toward the member
    /// cap: the providers/targets union mirrors every structured
    /// step and a repeated nested step re-fields its members, so
    /// occurrence counting set `unprovable` (deny-whole) for combos
    /// whose distinct members fit. Distinct members past the cap
    /// still deny.
    #[test]
    fn configured_duplicates_count_once_toward_member_cap() {
        let state = AppState::for_tests(Vec::new(), None);
        // 64 distinct members fielded 100 times: 6,400 occurrences,
        // past the cap, but only 64 distinct members to prove.
        seed(
            &state,
            "dup-inner",
            (0..64).map(|i| format!("openai/d{i}")).collect(),
            vec![],
        );
        seed(&state, "dup-top", repeat("dup-inner", 100), vec![]);
        let members = configured_members(&state, "dup-top").expect("named combo");
        assert_eq!(members.members.len(), 64);
        assert!(!members.unprovable);

        // A duplicate after the distinct cap is exactly full is not
        // a member past the cap.
        let mut at_cap: Vec<String> = (0..MAX_CONFIGURED_MEMBERS)
            .map(|i| format!("openai/m{i}"))
            .collect();
        at_cap.push("openai/m0".to_string());
        seed(&state, "at-cap-dup", at_cap, vec![]);
        let members = configured_members(&state, "at-cap-dup").expect("named combo");
        assert_eq!(members.members.len(), MAX_CONFIGURED_MEMBERS);
        assert!(!members.unprovable);

        // Control: one distinct member past the cap still denies.
        seed(
            &state,
            "over-cap",
            (0..=MAX_CONFIGURED_MEMBERS)
                .map(|i| format!("openai/m{i}"))
                .collect(),
            vec![],
        );
        let members = configured_members(&state, "over-cap").expect("named combo");
        assert_eq!(members.members.len(), MAX_CONFIGURED_MEMBERS);
        assert!(members.unprovable);
    }

    /// Deterministic exhaustion at an injected small limit: exactly
    /// the declared prefix materialises, in both expanders, and the
    /// per-call metadata-index build is charged to the same budget.
    #[test]
    fn small_visit_limit_bounds_both_expanders() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs: Vec<String> = (0..10).map(|i| format!("openai/m{i}")).collect();
        let (groups, ctx) = dispatch(&state, &specs, 3);
        let models: Vec<String> = flat(groups).iter().map(|c| c.model.clone()).collect();
        assert_eq!(models, vec!["m0", "m1", "m2"]);
        assert!(ctx.truncated && ctx.visits_used == 3);

        let (out, ctx) = configured(&state, &specs, 3);
        assert_eq!(out.members.len(), 3);
        assert!(out.unprovable && ctx.visits_used == 3);

        let targets: Vec<ComboTarget> = (0..10)
            .map(|i| ComboTarget {
                target: format!("openai/m{i}"),
                enabled: true,
                ..Default::default()
            })
            .collect();
        let mut ctx = ExpansionCtx::new(5);
        let mut chain = vec!["top".to_string()];
        let groups = expand_groups_budgeted(
            &state,
            &specs[..1],
            &targets,
            "m",
            0,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        );
        assert!(groups.is_empty() && ctx.truncated && ctx.visits_used == 5);
    }

    /// Truncation honesty is one context-level flag for every source
    /// (visit budget, candidate cap, depth), not a stamp on the last
    /// materialised candidate: each repro below lost the stamp (or
    /// never made one) and reached the caller silent. Every survivor
    /// set must carry `expansion_truncated`.
    #[test]
    fn cap_and_depth_truncation_survives_filtering() {
        // Auto-roster overflow as the last step: the roster loop used
        // to break on the cap without stamping, and with no spec after
        // it the outer cap check never ran.
        let mut state = auto_state();
        state.config.credentials.insert(
            "groq".into(),
            crate::config::ProviderCredentials {
                api_key: Some("k".into()),
                model_list: vec!["llama-x".into()],
                ..Default::default()
            },
        );
        let mut probe = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        assert!(
            probe.auto_roster(&state, "auto/best").len() >= 2,
            "roster must overflow the one remaining candidate slot"
        );
        let mut specs: Vec<String> = (0..MAX_EXPANDED_CANDIDATES - 1)
            .map(|i| format!("openai/m{i}"))
            .collect();
        specs.push("auto/best".into());
        seed(&state, "roster-overflow", specs, vec![]);
        let out = resolve_candidates(&state, "roster-overflow");
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES, "{out:?}");
        assert!(
            out.iter().any(|c| c.expansion_truncated),
            "roster overflow must not be silent"
        );

        // Depth drop with empty `out`, then a leaf: the stamp used to
        // land on `out.last_mut()` — nothing — and the leaf resolved
        // unstamped.
        let state = AppState::for_tests(Vec::new(), None);
        for level in 0..8 {
            seed(
                &state,
                &format!("deep-{level}"),
                vec![format!("deep-{}", level + 1)],
                vec![],
            );
        }
        seed(&state, "deep-8", vec!["openai/deep-leaf".into()], vec![]);
        seed(
            &state,
            "depth-first",
            vec!["deep-0".into(), "openai/leaf".into()],
            vec![],
        );
        let out = resolve_candidates(&state, "depth-first");
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].model, "leaf");
        assert!(
            out[0].expansion_truncated,
            "depth drop before the leaf must not be silent"
        );

        // Stamped duplicate deduped away: cap stamp lands on the
        // second `openai/a`, dedupe merges it into the first.
        let state = AppState::for_tests(Vec::new(), None);
        let mut specs = vec!["openai/a".to_string()];
        specs.extend((0..254).map(|i| format!("openai/m{i}")));
        specs.push("openai/a".into());
        specs.push("openai/dropped".into());
        seed(&state, "dedupe-stamp", specs, vec![]);
        let out = resolve_candidates(&state, "dedupe-stamp");
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES - 1, "{out:?}");
        assert!(
            out.iter().any(|c| c.expansion_truncated),
            "dedupe must not swallow the truncation stamp"
        );

        // Stamped candidate hidden-filtered away: cap stamp lands on
        // the hidden last candidate, visible filtering drops it.
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "hidden-openai".into(),
                provider: "openai".into(),
                hidden_models: vec!["hidden-m".into()],
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        let mut specs: Vec<String> = (0..MAX_EXPANDED_CANDIDATES - 1)
            .map(|i| format!("openai/m{i}"))
            .collect();
        specs.push("openai/hidden-m".into());
        specs.push("openai/dropped".into());
        seed(&state, "hidden-stamp", specs, vec![]);
        let out = resolve_candidates(&state, "hidden-stamp");
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES - 1, "{out:?}");
        assert!(out.iter().all(|c| c.model != "hidden-m"));
        assert!(
            out.iter().any(|c| c.expansion_truncated),
            "hidden filtering must not swallow the truncation stamp"
        );
    }

    /// The same target named normally and as a quota-only reserve is
    /// one set of lanes: keeping both let the reserve copy redraw the
    /// exact credential the normal copy just dispatched (soft
    /// cooldowns soft-skip it, then the half-open probe dispatches
    /// it). The normal copy wins in either declaration order, at its
    /// own position, with weights summed; a reserve pinned to a
    /// sibling connection stays separate, and subset spelling
    /// (order/duplicates) does not split one restriction in two.
    #[test]
    fn normal_and_reserve_twins_collapse_to_the_normal_copy() {
        let state = AppState::for_tests(Vec::new(), None);
        let step = |target: &str, reserve: bool, pin: Option<&str>| ComboTarget {
            target: target.to_string(),
            enabled: true,
            weight: if reserve { 3.0 } else { 2.0 },
            fallback_only_on_quota_exhaustion: reserve,
            connection_id: pin.map(str::to_string),
            ..Default::default()
        };
        let specs =
            |targets: &[ComboTarget]| targets.iter().map(|t| t.target.clone()).collect::<Vec<_>>();

        // Normal first, reserve twin second.
        let targets = vec![
            step("openai/m", false, Some("conn-1")),
            step("openai/m", true, Some("conn-1")),
            step("openai/other", false, None),
        ];
        seed(&state, "reserve-twin", specs(&targets), targets);
        let out = resolve_candidates(&state, "reserve-twin");
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].model, "m");
        assert!(!out[0].quota_only, "normal copy must win: {out:?}");
        assert_eq!(out[0].weight, 5.0, "declared weights sum: {out:?}");

        // Reserve first: the normal copy keeps its own position,
        // after the sibling declared between the twins.
        let targets = vec![
            step("openai/m", true, Some("conn-1")),
            step("openai/other", false, None),
            step("openai/m", false, Some("conn-1")),
        ];
        seed(&state, "reserve-first-twin", specs(&targets), targets);
        let out = resolve_candidates(&state, "reserve-first-twin");
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(out[0].model, "other", "{out:?}");
        assert_eq!(out[1].model, "m");
        assert!(!out[1].quota_only, "normal copy must win: {out:?}");
        assert_eq!(out[1].weight, 5.0, "declared weights sum: {out:?}");

        // A reserve pinned to a sibling connection is a distinct
        // credential and stays.
        let targets = vec![
            step("openai/m", false, Some("conn-1")),
            step("openai/m", true, Some("conn-2")),
        ];
        seed(&state, "reserve-sibling", specs(&targets), targets);
        let out = resolve_candidates(&state, "reserve-sibling");
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(!out[0].quota_only && out[1].quota_only, "{out:?}");

        // Subset order/duplicates are one restriction, not two.
        let subset = |reserve: bool, ids: &[&str]| ComboTarget {
            allowed_connection_ids: ids.iter().map(|id| id.to_string()).collect(),
            ..step("openai/m", reserve, None)
        };
        let targets = vec![
            subset(false, &["conn-2", "conn-1", "conn-1"]),
            subset(true, &["conn-1", "conn-2"]),
        ];
        seed(&state, "reserve-subset-twin", specs(&targets), targets);
        let out = resolve_candidates(&state, "reserve-subset-twin");
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(!out[0].quota_only, "normal copy must win: {out:?}");
    }

    /// Exact fit is not truncation, and a cycle skip is not
    /// truncation either (the ancestor fields the members; configured
    /// expansion still denies on a cycle, tested above).
    #[test]
    fn exact_fit_and_cycle_are_not_truncation() {
        let state = AppState::for_tests(Vec::new(), None);
        let specs: Vec<String> = (0..MAX_EXPANDED_CANDIDATES)
            .map(|i| format!("openai/m{i}"))
            .collect();
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), MAX_EXPANDED_CANDIDATES);
        assert!(!ctx.truncated, "exact candidate-cap fit truncated");

        seed(
            &state,
            "selfy",
            vec!["openai/a".into(), "selfy".into(), "openai/b".into()],
            vec![],
        );
        let out = resolve_candidates(&state, "selfy");
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(
            out.iter().all(|c| !c.expansion_truncated),
            "cycle skip must not stamp truncation: {out:?}"
        );
    }

    /// Disabled-heavy aggregators are legal graphs, not pathological
    /// ones: 16 nested combos each carrying 1024 targets of which one
    /// is enabled must resolve whole. Charging the metadata scan 1:1
    /// spent the entire visit budget on disabled entries and
    /// false-truncated (and scoped-denied) the tail.
    #[test]
    fn disabled_heavy_aggregator_is_not_visit_truncated() {
        let state = AppState::for_tests(Vec::new(), None);
        for i in 0..16 {
            let mut targets = vec![ComboTarget {
                target: format!("openai/leaf{i}"),
                enabled: true,
                ..Default::default()
            }];
            targets.extend((0..1023).map(|j| ComboTarget {
                target: format!("openai/off{j}"),
                enabled: false,
                ..Default::default()
            }));
            seed(
                &state,
                &format!("agg-{i}"),
                vec![format!("openai/leaf{i}")],
                targets,
            );
        }
        let specs: Vec<String> = (0..16).map(|i| format!("agg-{i}")).collect();
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), 16);
        assert!(!ctx.truncated, "disabled-heavy legal graph truncated");
        assert!(
            ctx.visits_used < MAX_EXPANSION_VISITS / 4,
            "scan charge still dominates: {} visits",
            ctx.visits_used
        );
    }

    /// The configured expander's disabled-target filter scan is
    /// charged (discounted): repeating a nested combo with 1024
    /// disabled targets must exhaust the budget and deny as
    /// `unprovable`, not scan for free per occurrence.
    #[test]
    fn configured_disabled_target_scan_is_charged() {
        let state = AppState::for_tests(Vec::new(), None);
        seed(
            &state,
            "disabled-heavy",
            vec!["openai/leaf".into()],
            (0..1024)
                .map(|j| ComboTarget {
                    target: format!("openai/off{j}"),
                    enabled: false,
                    ..Default::default()
                })
                .collect(),
        );
        // Per occurrence: spec + leaf + ceil(1024/16) scan = 66
        // visits; 300 occurrences cannot fit a 660-visit budget.
        let (out, ctx) = configured(&state, &repeat("disabled-heavy", 300), 660);
        assert!(out.unprovable, "disabled scan must exhaust and deny");
        assert!(ctx.visits_used <= 660, "visits {}", ctx.visits_used);
        assert!(
            out.members.len() < 300,
            "scan was free: {} members",
            out.members.len()
        );
    }

    /// Exact fit plus a trailing spec that yields nothing is a
    /// complete unfolding, not truncation: the cap check used to
    /// fire before skip evaluation, so a cycle / schedule-inactive /
    /// local-lane-unopted / empty-inner tail stamped truncation and
    /// a restricted key was denied whole for a whole chain. Only a
    /// trailing spec that would actually materialise truncates.
    #[test]
    fn exact_fit_trailing_pruned_specs_are_not_truncation() {
        let state = AppState::for_tests(Vec::new(), None);
        seed(&state, "empty-inner", vec![], vec![]);
        seed(&state, "top", vec!["openai/a".into()], vec![]);
        let leaves: Vec<String> = (0..MAX_EXPANDED_CANDIDATES)
            .map(|i| format!("openai/m{i}"))
            .collect();

        // Cycle (both spellings are one chain entry), local lane
        // with no opt-in, and empty inner combo.
        for trailing in ["top", "combo/top", "ollama/m", "empty-inner"] {
            let mut specs = leaves.clone();
            specs.push(trailing.to_string());
            let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
            let out = flat(groups);
            assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES, "trailing {trailing}");
            assert!(
                !ctx.truncated,
                "exact fit + trailing {trailing} truncated"
            );
            assert!(
                out.iter().all(|c| !c.expansion_truncated),
                "trailing {trailing} stamped a candidate"
            );
        }

        // `combo/<name>` self-reference is a cycle skip on its own,
        // not one more level of expansion.
        let (groups, ctx) = dispatch(&state, &["combo/top".to_string()], MAX_EXPANSION_VISITS);
        assert!(groups.is_empty() && !ctx.truncated, "{groups:?}");

        // Schedule-inactive trailing leaf (direct step metadata).
        let now = crate::router::schedule::now_unix();
        let clock = crate::router::schedule::local_clock("UTC", now).expect("UTC must resolve");
        let closed = crate::router::schedule::TargetSchedule {
            timezone: "UTC".to_string(),
            mode: None,
            windows: vec![crate::router::schedule::ScheduleWindow {
                days: vec![crate::router::schedule::COMBO_SCHEDULE_DAYS[(clock.day + 3) % 7]
                    .to_string()],
                start: "00:00".to_string(),
                end: "24:00".to_string(),
            }],
        };
        assert!(!closed.is_active_at(now));
        let mut specs = leaves.clone();
        specs.push("openai/sched".to_string());
        let targets = vec![ComboTarget {
            target: "openai/sched".into(),
            enabled: true,
            schedule: Some(closed),
            ..Default::default()
        }];
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        let out = flat(expand_groups_budgeted(
            &state,
            &specs,
            &targets,
            "m",
            0,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        ));
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES);
        assert!(!ctx.truncated, "exact fit + schedule-inactive tail truncated");

        // Pruned tail inside a nested combo that fills the cap, and
        // another pruned spec after it in the enclosing combo.
        let mut inner = leaves.clone();
        inner.push("ollama/m".to_string());
        seed(&state, "inner-exact", inner, vec![]);
        let specs = vec!["inner-exact".to_string(), "empty-inner".to_string()];
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), MAX_EXPANDED_CANDIDATES);
        assert!(!ctx.truncated, "nested exact fit + pruned tails truncated");

        // Control: a trailing leaf that would materialise past the
        // cap still truncates honestly.
        let mut specs = leaves;
        specs.push("openai/extra".to_string());
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        let out = flat(groups);
        assert_eq!(out.len(), MAX_EXPANDED_CANDIDATES);
        assert!(ctx.truncated, "materialising tail past the cap must truncate");
        assert!(out.iter().any(|c| c.expansion_truncated));
    }

    /// A diamond of pruned local-lane steps pays one
    /// `providers_with_keys` store scan per expansion, not one per
    /// spec: the opt-in set is memoised on the context. Non-local
    /// leaves never trigger the scan, and an opted-in lane still
    /// fields candidates from the same snapshot.
    #[test]
    fn local_lane_diamond_scans_store_once() {
        let state = AppState::for_tests(Vec::new(), None);
        seed(&state, "local-inner", repeat("ollama/m", 4), vec![]);
        let (groups, ctx) = dispatch(&state, &repeat("local-inner", 100), MAX_EXPANSION_VISITS);
        assert!(groups.is_empty());
        assert!(!ctx.truncated, "pruned local diamond truncated");
        // 100 occurrences x (1 nested spec + 4 local specs).
        assert_eq!(ctx.visits_used, 500);
        assert_eq!(
            ctx.keyed_provider_scans, 1,
            "local-lane opt-in must be scanned once per expansion"
        );

        let (groups, ctx) = dispatch(&state, &repeat("openai/m", 4), MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), 4);
        assert_eq!(ctx.keyed_provider_scans, 0, "non-local leaves scanned the store");

        // Repeated unknown tokens resolve once: the dynamic
        // fallback scan is memoised per token on the context.
        let (groups, ctx) = dispatch(&state, &repeat("nosuch/m", 20), MAX_EXPANSION_VISITS);
        assert_eq!(flat(groups).len(), 20);
        assert_eq!(ctx.resolved_tokens.len(), 1);

        let mut state = AppState::for_tests(Vec::new(), None);
        state.config.credentials.insert(
            "ollama".into(),
            crate::config::ProviderCredentials {
                ..Default::default()
            },
        );
        let specs = vec![
            "lmstudio/m".to_string(),
            "ollama/m".to_string(),
            "lmstudio/m".to_string(),
        ];
        let (groups, ctx) = dispatch(&state, &specs, MAX_EXPANSION_VISITS);
        let out = flat(groups);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].provider, "ollama");
        assert!(!ctx.truncated);
        assert_eq!(ctx.keyed_provider_scans, 1);
    }

    /// Depth-blocking a step that yields nothing (empty inner
    /// combo, empty auto roster) drops nothing: no truncation in
    /// dispatch, no `unprovable` in configured expansion. A
    /// non-empty auto roster at depth still truncates/denies.
    #[test]
    fn depth_blocked_empty_steps_are_not_truncation() {
        let state = AppState::for_tests(Vec::new(), None);
        *state.free_lane_opt_in.write().unwrap() =
            crate::opencode_free::FreeLaneOptIn::disabled();
        seed(&state, "empty-inner", vec![], vec![]);
        let specs = vec![
            "empty-inner".to_string(),
            "auto/best".to_string(),
            "openai/leaf".to_string(),
        ];
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        let out = flat(expand_groups_budgeted(
            &state,
            &specs,
            &[],
            "m",
            MAX_COMBO_DEPTH,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        ));
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].model, "leaf");
        assert!(!ctx.truncated, "depth-blocked empty steps truncated");

        let mut out = ConfiguredMembers {
            members: Vec::new(),
            unprovable: false,
            seen: std::collections::HashSet::new(),
        };
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        expand_configured(
            &state,
            &mut specs[..2].iter().map(|spec| spec.as_str()),
            "top",
            MAX_COMBO_DEPTH,
            &mut chain,
            &mut out,
            &mut ctx,
        );
        assert!(out.members.is_empty() && !out.unprovable);

        // Proving a disabled-heavy inner empty is charged at the
        // discounted scan rate, not free per occurrence.
        seed(
            &state,
            "disabled-empty",
            vec![],
            (0..1024)
                .map(|j| ComboTarget {
                    target: format!("openai/off{j}"),
                    enabled: false,
                    ..Default::default()
                })
                .collect(),
        );
        let mut out = ConfiguredMembers {
            members: Vec::new(),
            unprovable: false,
            seen: std::collections::HashSet::new(),
        };
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        expand_configured(
            &state,
            &mut ["disabled-empty"].into_iter(),
            "top",
            MAX_COMBO_DEPTH,
            &mut chain,
            &mut out,
            &mut ctx,
        );
        assert!(out.members.is_empty() && !out.unprovable);
        // Spec visit + ceil(1024/16) disabled-scan visits.
        assert_eq!(ctx.visits_used, 65);

        // Control: a roster that would field members at depth.
        let state = auto_state();
        let specs = vec!["auto/best".to_string()];
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        let groups = expand_groups_budgeted(
            &state,
            &specs,
            &[],
            "m",
            MAX_COMBO_DEPTH,
            &mut chain,
            "top",
            None,
            None,
            &mut ctx,
        );
        assert!(groups.is_empty() && ctx.truncated);

        let mut out = ConfiguredMembers {
            members: Vec::new(),
            unprovable: false,
            seen: std::collections::HashSet::new(),
        };
        let mut ctx = ExpansionCtx::new(MAX_EXPANSION_VISITS);
        let mut chain = vec!["top".to_string()];
        expand_configured(
            &state,
            &mut specs.iter().map(|spec| spec.as_str()),
            "top",
            MAX_COMBO_DEPTH,
            &mut chain,
            &mut out,
            &mut ctx,
        );
        assert!(out.members.is_empty() && out.unprovable);
    }
}
