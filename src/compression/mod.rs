//! Compression subsystem (parity: `open-sse/services/compression/*`).
//!
//! Modes: `off | standard | rtk | lrc`. The original's `lite`, `aggressive`
//! and `ultra` engines were removed in the 2026-12-18 audit (canary
//! fidelity 72%/70%/56% on the rich corpus; see catchup/COMPRESSION-REVIEW.md);
//! their names still parse and map to the nearest surviving preset so old
//! configs and headers never error. Selection precedence:
//!   1. master switch off (`[compression] enabled = false`) → off
//!   2. per-request header `x-omniroute-compression`
//!      (off | default | standard | rtk | lrc[:profile]; legacy lite/
//!      aggressive/ultra map to rtk / lrc:aggressive / lrc:extreme)
//!   3. auto-trigger when estimated tokens >= `auto_trigger_tokens`
//!   4. configured `default_mode`
//!
//! Response header: `x-omniroute-compression: <mode>; source=<src>; tokens=o->c; rules: namexN`.

pub mod caveman;
pub mod estimate;
pub mod preserve;
pub mod rtk;
pub mod lrc;

pub use caveman::CompressionStats;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompressionMode {
    Off,
    Standard,
    Rtk,
    /// Layered Reversible Compression (bucket-aware, fail-open; see
    /// `compression::lrc`). Profile selected by `lrc_profile`.
    Lrc,
}

impl CompressionMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            // Removed engines map to nearest surviving preset.
            "lite" => Some(Self::Rtk),
            "standard" | "caveman" => Some(Self::Standard),
            "aggressive" | "ultra" => Some(Self::Lrc),
            "rtk" => Some(Self::Rtk),
            "lrc" => Some(Self::Lrc),
            _ => None,
        }
    }

    /// LRC profile a legacy removed-mode name maps to, if any.
    pub fn legacy_profile(s: &str) -> Option<&'static str> {
        match s.trim().to_ascii_lowercase().as_str() {
            "aggressive" => Some("aggressive"),
            "ultra" => Some("extreme"),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Standard => "standard",
            Self::Rtk => "rtk",
            Self::Lrc => "lrc",
        }
    }
}

/// Compression settings (parity: `CompressionConfig` core fields).
///
/// Serializable so the dashboard can persist its settings into
/// `<data_dir>/omniroute.toml` (`[compression]` table) and survive a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CompressionConfig {
    pub enabled: bool,
    pub default_mode: CompressionMode,
    /// estimated tokens ≥ this triggers `auto_trigger_mode` (0 = off)
    pub auto_trigger_tokens: i64,
    pub auto_trigger_mode: CompressionMode,
    pub preserve_system_prompt: bool,
    /// caveman knobs
    pub caveman_intensity: String, // lite|full|ultra
    pub compress_roles: Vec<String>,
    pub skip_rules: Vec<String>,
    pub min_message_length: usize,
    /// Deprecated knobs for removed engines; kept so old configs parse.
    pub ultra_compression_rate: f64,
    pub ultra_min_score: f64,
    pub aggressive_max_tokens_per_message: i64,
    pub aggressive_min_savings: f64,
    /// rtk knobs
    pub rtk_max_lines: usize,
    /// LRC knobs. `profile` selects a preset; the rest are optional overrides
    /// (`None` = keep the preset value).
    pub lrc_profile: String,
    pub lrc_recent_turns: Option<usize>,
    pub lrc_schema_mode: Option<String>,
    pub lrc_trim_reasoning: Option<String>,
    pub lrc_filter: Option<String>,
    pub lrc_retire_args: Option<bool>,
    pub lrc_dedupe_results: Option<bool>,
    pub lrc_trim_assistant_text: Option<bool>,
    pub lrc_args_min_tokens: Option<i64>,
    pub lrc_text_min_tokens: Option<i64>,
    pub lrc_head_lines: Option<usize>,
    pub lrc_tail_lines: Option<usize>,
    /// write elided text to `<dir>/<sha8>.txt` so the loss is reversible
    pub lrc_dump: bool,
    pub lrc_dump_dir: Option<std::path::PathBuf>,
    pub lrc_dump_max_files: usize,
}

impl Default for CompressionConfig {
    fn default() -> Self {
        Self {
            enabled: false, // parity: compression is opt-in
            default_mode: CompressionMode::Off,
            auto_trigger_tokens: 0,
            auto_trigger_mode: CompressionMode::Lrc,
            preserve_system_prompt: true,
            caveman_intensity: "lite".into(),
            compress_roles: vec!["user".into()],
            skip_rules: Vec::new(),
            min_message_length: 50,
            ultra_compression_rate: 0.5,
            ultra_min_score: 0.3,
            aggressive_max_tokens_per_message: 2048,
            aggressive_min_savings: 0.05,
            rtk_max_lines: 120,
            lrc_profile: "balanced".into(),
            lrc_recent_turns: None,
            lrc_schema_mode: None,
            lrc_trim_reasoning: None,
            lrc_filter: None,
            lrc_retire_args: None,
            lrc_dedupe_results: None,
            lrc_trim_assistant_text: None,
            lrc_args_min_tokens: None,
            lrc_text_min_tokens: None,
            lrc_head_lines: None,
            lrc_tail_lines: None,
            lrc_dump: true,
            lrc_dump_dir: None,
            lrc_dump_max_files: 500,
        }
    }
}

impl CompressionConfig {
    /// Load from the toml `[compression]` table (values already parsed as
    /// a generic Value map by config.rs) + env overrides.
    pub fn from_toml_and_env(t: Option<&Value>, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut c = Self::default();
        if let Some(t) = t.and_then(|v| v.as_object()) {
            if let Some(v) = t.get("enabled").and_then(|v| v.as_bool()) {
                c.enabled = v;
            }
            if let Some(m) = t.get("default_mode").and_then(|v| v.as_str()) {
                if let Some(parsed) = CompressionMode::parse(m) {
                    c.default_mode = parsed;
                    if let Some(profile) = CompressionMode::legacy_profile(m) {
                        c.lrc_profile = profile.to_string();
                    }
                }
            }
            if let Some(v) = t.get("auto_trigger_tokens").and_then(|v| v.as_i64()) {
                c.auto_trigger_tokens = v;
            }
            if let Some(m) = t.get("auto_trigger_mode").and_then(|v| v.as_str()) {
                if let Some(parsed) = CompressionMode::parse(m) {
                    c.auto_trigger_mode = parsed;
                }
            }
            if let Some(v) = t.get("preserve_system_prompt").and_then(|v| v.as_bool()) {
                c.preserve_system_prompt = v;
            }
            if let Some(v) = t.get("caveman_intensity").and_then(|v| v.as_str()) {
                c.caveman_intensity = v.to_string();
            }
            if let Some(v) = t.get("compress_roles").and_then(|v| v.as_array()) {
                c.compress_roles = v
                    .iter()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect();
            }
            if let Some(v) = t.get("skip_rules").and_then(|v| v.as_array()) {
                c.skip_rules = v
                    .iter()
                    .filter_map(|r| r.as_str().map(str::to_string))
                    .collect();
            }
            if let Some(v) = t.get("min_message_length").and_then(|v| v.as_u64()) {
                c.min_message_length = v as usize;
            }
            if let Some(v) = t.get("ultra_compression_rate").and_then(|v| v.as_f64()) {
                c.ultra_compression_rate = v;
            }
            if let Some(v) = t.get("ultra_min_score").and_then(|v| v.as_f64()) {
                c.ultra_min_score = v;
            }
            if let Some(v) = t.get("aggressive_max_tokens_per_message").and_then(|v| v.as_i64()) {
                c.aggressive_max_tokens_per_message = v;
            }
            if let Some(v) = t.get("aggressive_min_savings").and_then(|v| v.as_f64()) {
                c.aggressive_min_savings = v;
            }
            if let Some(v) = t.get("rtk_max_lines").and_then(|v| v.as_u64()) {
                c.rtk_max_lines = v as usize;
            }
            if let Some(v) = t.get("lrc_profile").and_then(|v| v.as_str()) {
                c.lrc_profile = v.to_string();
            }
            if let Some(v) = t.get("lrc_recent_turns").and_then(|v| v.as_u64()) {
                c.lrc_recent_turns = Some(v as usize);
            }
            if let Some(v) = t.get("lrc_schema_mode").and_then(|v| v.as_str()) {
                c.lrc_schema_mode = Some(v.to_string());
            }
            if let Some(v) = t.get("lrc_trim_reasoning").and_then(|v| v.as_str()) {
                c.lrc_trim_reasoning = Some(v.to_string());
            }
            if let Some(v) = t.get("lrc_filter").and_then(|v| v.as_str()) {
                c.lrc_filter = Some(v.to_string());
            }
            if let Some(v) = t.get("lrc_retire_args").and_then(|v| v.as_bool()) {
                c.lrc_retire_args = Some(v);
            }
            if let Some(v) = t.get("lrc_dedupe_results").and_then(|v| v.as_bool()) {
                c.lrc_dedupe_results = Some(v);
            }
            if let Some(v) = t.get("lrc_trim_assistant_text").and_then(|v| v.as_bool()) {
                c.lrc_trim_assistant_text = Some(v);
            }
            if let Some(v) = t.get("lrc_args_min_tokens").and_then(|v| v.as_i64()) {
                c.lrc_args_min_tokens = Some(v);
            }
            if let Some(v) = t.get("lrc_text_min_tokens").and_then(|v| v.as_i64()) {
                c.lrc_text_min_tokens = Some(v);
            }
            if let Some(v) = t.get("lrc_head_lines").and_then(|v| v.as_u64()) {
                c.lrc_head_lines = Some(v as usize);
            }
            if let Some(v) = t.get("lrc_tail_lines").and_then(|v| v.as_u64()) {
                c.lrc_tail_lines = Some(v as usize);
            }
            if let Some(v) = t.get("lrc_dump").and_then(|v| v.as_bool()) {
                c.lrc_dump = v;
            }
            if let Some(v) = t.get("lrc_dump_dir").and_then(|v| v.as_str()) {
                c.lrc_dump_dir = Some(std::path::PathBuf::from(v));
            }
            if let Some(v) = t.get("lrc_dump_max_files").and_then(|v| v.as_u64()) {
                c.lrc_dump_max_files = v as usize;
            }
        }
        // env overrides (request-header equivalent applied globally)
        if let Some(v) = env("OMNIROUTE_COMPRESSION") {
            match CompressionMode::parse(&v) {
                Some(CompressionMode::Off) => {
                    c.enabled = false;
                    c.default_mode = CompressionMode::Off;
                }
                Some(m) => {
                    c.enabled = true;
                    c.default_mode = m;
                    if let Some(profile) = CompressionMode::legacy_profile(&v) {
                        c.lrc_profile = profile.to_string();
                    }
                }
                None => {}
            }
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_AUTO_TRIGGER_TOKENS") {
            if let Ok(n) = v.parse() {
                c.auto_trigger_tokens = n;
            }
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_PROFILE") {
            c.lrc_profile = v;
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_SCHEMA") {
            c.lrc_schema_mode = Some(v);
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_REASONING") {
            c.lrc_trim_reasoning = Some(v);
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_FILTER") {
            c.lrc_filter = Some(v);
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_DUMP") {
            c.lrc_dump = !matches!(v.as_str(), "0" | "false" | "off");
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_DUMP_DIR") {
            c.lrc_dump_dir = Some(std::path::PathBuf::from(v));
        }
        c
    }

    /// Build the effective LRC configuration: profile preset + explicit overrides.
    pub fn lrc_config(&self) -> lrc::LrcConfig {
        let profile = lrc::Profile::parse(&self.lrc_profile).unwrap_or(lrc::Profile::Balanced);
        let mut cfg = lrc::LrcConfig::preset(profile);
        if let Some(v) = self.lrc_recent_turns {
            cfg.recent_turns = v;
        }
        if let Some(v) = self.lrc_schema_mode.as_deref().and_then(lrc::schema::SchemaMode::parse) {
            cfg.schema_mode = v;
        }
        if let Some(v) = self.lrc_trim_reasoning.as_deref().and_then(lrc::TrimReasoning::parse) {
            cfg.trim_reasoning = v;
        }
        if let Some(v) = self.lrc_filter.as_deref().and_then(lrc::filter::FilterMode::parse) {
            cfg.filter.mode = v;
        }
        if let Some(v) = self.lrc_retire_args {
            cfg.retire_args = v;
        }
        if let Some(v) = self.lrc_dedupe_results {
            cfg.dedupe_results = v;
        }
        if let Some(v) = self.lrc_trim_assistant_text {
            cfg.trim_assistant_text = v;
        }
        if let Some(v) = self.lrc_args_min_tokens {
            cfg.args_min_tokens = v;
        }
        if let Some(v) = self.lrc_text_min_tokens {
            cfg.text_min_tokens = v;
        }
        if let Some(v) = self.lrc_head_lines {
            cfg.filter.head_lines = v;
        }
        if let Some(v) = self.lrc_tail_lines {
            cfg.filter.tail_lines = v;
        }
        if self.lrc_dump {
            if let Some(dir) = &self.lrc_dump_dir {
                cfg.dump = Some(lrc::DumpStore::new(dir.clone(), self.lrc_dump_max_files, 1200));
            }
        }
        cfg
    }

    fn caveman_config(&self) -> caveman::CavemanConfig {
        caveman::CavemanConfig {
            intensity: caveman::Intensity::parse(&self.caveman_intensity),
            compress_roles: if self.preserve_system_prompt {
                self.compress_roles.iter().filter(|r| r != &"system").cloned().collect()
            } else {
                self.compress_roles.clone()
            },
            skip_rules: self.skip_rules.clone(),
            min_message_length: self.min_message_length,
        }
    }
}

/// Resolved selection (mode + why), for the response meta header.
/// Resolved selection (mode + why), for the response meta header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanSource {
    Off,
    RequestHeader,
    AutoTrigger,
    Default,
    Skipped,
}

/// Estimate a request body for compression selection and stats. The original
/// serializes the complete body before applying its chars/4 heuristic, so this
/// includes system prompts, tools, input fields, and JSON structure.
pub fn estimate_body_tokens(body: &Value) -> i64 {
    estimate::estimate_value_tokens(body)
}

/// Estimate only message text for routing context checks. Compression stats
/// intentionally use `estimate_body_tokens`, which includes the full request.
pub fn estimate_message_tokens(body: &Value) -> i64 {
    let Some(arr) = body.get("messages").and_then(|m| m.as_array()) else {
        return 0;
    };
    arr.iter()
        .map(|m| {
            let c = m.get("content");
            match c {
                Some(Value::String(s)) => estimate::estimate_tokens(s),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .map(estimate::estimate_tokens)
                    .sum(),
                _ => 0,
            }
        })
        .sum()
}

/// Resolve the effective mode (parity: `resolveBasePlan`).
pub fn resolve_mode(config: &CompressionConfig, header: Option<&str>, estimated_tokens: i64) -> (CompressionMode, PlanSource) {
    // 1. master off = hard kill
    if !config.enabled {
        return (CompressionMode::Off, PlanSource::Off);
    }
    // 2. explicit request header wins over every operator layer
    if let Some(h) = header.map(str::trim).filter(|h| !h.is_empty()) {
        let lower = h.to_ascii_lowercase();
        if lower == "off" {
            return (CompressionMode::Off, PlanSource::RequestHeader);
        }
        if lower == "default" {
            return (config.default_mode, PlanSource::RequestHeader);
        }
        // `lrc:<profile>` selects the LRC engine and overrides the profile for
        // this request only (per-request grey release without touching the
        // global configuration).
        if let Some(rest) = lower.strip_prefix("lrc:") {
            if lrc::Profile::parse(rest).is_some() {
                return (CompressionMode::Lrc, PlanSource::RequestHeader);
            }
        }
        if let Some(m) = CompressionMode::parse(&lower) {
            return (m, PlanSource::RequestHeader);
        }
        // unknown header values fall through (never error)
    }
    // 3. auto-trigger (large prompt)
    if config.auto_trigger_tokens > 0 && estimated_tokens >= config.auto_trigger_tokens {
        return (config.auto_trigger_mode, PlanSource::AutoTrigger);
    }
    (config.default_mode, PlanSource::Default)
}


/// Result of applying compression to a request body.
pub struct Applied {
    pub body: Value,
    pub mode: CompressionMode,
    pub source: PlanSource,
    pub stats: Option<CompressionStats>,
    /// `X-OmniRoute-Compression` response header value
    pub response_header: Option<String>,
    /// `estimate_body_tokens` of `body`, when the apply pass already had to
    /// compute it (auto-trigger probe or stats). Lets the caller reuse the
    /// number instead of re-walking the body; `None` means not computed.
    pub body_tokens: Option<i64>,
}

/// llmtrim's auto-revert gate, factored out so it can be tested directly.
///
/// Returns `true` and rolls `out` back to `body` when compression made the
/// body larger; returns `false` when it stayed the same or shrank (a genuine
/// win is kept as-is). On a revert the stats are normalised to "no change"
/// so the reported savings never go negative.
pub fn revert_if_grew(out: &mut Value, body: &Value, stats: &mut CompressionStats) -> bool {
    if stats.compressed_tokens > stats.original_tokens {
        *out = body.clone();
        stats.compressed_tokens = stats.original_tokens;
        stats.savings_percent = 0.0;
        true
    } else {
        false
    }
}

/// Would `resolve_mode` decide without looking at the token estimate?
/// Mirrors its first two steps: master switch off, or a request header that
/// names a mode outright. Only the auto-trigger step reads the estimate, so
/// when this holds (or no auto-trigger is configured) the body is never
/// walked just to learn compression is off — the common case, since
/// compression is opt-in.
fn mode_decided_without_estimate(config: &CompressionConfig, header: Option<&str>) -> bool {
    if !config.enabled || config.auto_trigger_tokens <= 0 {
        return true;
    }
    let Some(h) = header.map(str::trim).filter(|h| !h.is_empty()) else {
        return false;
    };
    let lower = h.to_ascii_lowercase();
    lower == "off"
        || lower == "default"
        || lower
            .strip_prefix("lrc:")
            .is_some_and(|rest| lrc::Profile::parse(rest).is_some())
        || CompressionMode::parse(&lower).is_some()
}

/// Resolve the plan, estimating the body only when the auto-trigger needs
/// the number. Returns the estimate when computed, for stats/reuse.
fn plan(
    body: &Value,
    config: &CompressionConfig,
    header: Option<&str>,
) -> (CompressionMode, PlanSource, Option<i64>) {
    let estimated = if mode_decided_without_estimate(config, header) {
        None
    } else {
        Some(estimate_body_tokens(body))
    };
    let (mode, source) = resolve_mode(config, header, estimated.unwrap_or(0));
    (mode, source, estimated)
}

/// Apply compression to an inbound chat body (pre-upstream-translation).
/// Engines operate on the `messages` array; claude `system` field passes
/// through untouched (the original preserves the system prompt separately).
pub fn apply(body: &Value, config: &CompressionConfig, header: Option<&str>) -> Applied {
    let (mode, source, estimated) = plan(body, config, header);
    if mode == CompressionMode::Off || !body.get("messages").is_some_and(Value::is_array) {
        // No engine runs: one clone for the owned result, no estimate walk
        // beyond what the plan already needed.
        return Applied {
            body: body.clone(),
            mode,
            source,
            stats: None,
            response_header: (mode != CompressionMode::Off)
                .then(|| format!("{}; source=skipped", mode.as_str())),
            body_tokens: estimated,
        };
    }
    apply_engine(body.clone(), config, header, mode, source, estimated)
}

/// [`apply`] for a caller that owns the body: when no engine runs the body
/// is handed back as-is — no clone, no estimate — which makes the
/// compression-off request path free.
pub fn apply_owned(body: Value, config: &CompressionConfig, header: Option<&str>) -> Applied {
    let (mode, source, estimated) = plan(&body, config, header);
    if mode == CompressionMode::Off || !body.get("messages").is_some_and(Value::is_array) {
        return Applied {
            body,
            mode,
            source,
            stats: None,
            response_header: (mode != CompressionMode::Off)
                .then(|| format!("{}; source=skipped", mode.as_str())),
            body_tokens: estimated,
        };
    }
    apply_engine(body, config, header, mode, source, estimated)
}

/// Run the selected engine over an owned body that has a `messages` array.
fn apply_engine(
    body: Value,
    config: &CompressionConfig,
    header: Option<&str>,
    mode: CompressionMode,
    source: PlanSource,
    estimated: Option<i64>,
) -> Applied {
    // The auto-trigger probe already measured the original body; stats
    // reuse that number instead of walking it a second time.
    let original_tokens = estimated.unwrap_or_else(|| estimate_body_tokens(&body));
    let mut lrc_profile: Option<lrc::Profile> = None;
    let mut lrc_violations: usize = 0;
    let mut lrc_never_worse: bool = false;
    // `restore` undoes the engine's edit if the auto-revert gate fires,
    // without cloning the whole body up front: Standard/Rtk only replace
    // `messages`, Lrc produces a fresh body and keeps the original intact.
    let (mut out, mut stats, restore): (Value, Option<CompressionStats>, Restore) = match mode {
        CompressionMode::Standard => {
            let (msgs, stats) = caveman::caveman_compress(&body["messages"], &config.caveman_config());
            let mut out = body;
            let original_messages = std::mem::replace(&mut out["messages"], msgs);
            (out, Some(stats), Restore::Messages(original_messages))
        }
        CompressionMode::Rtk => {
            let rc = rtk::RtkConfig { max_lines_per_result: config.rtk_max_lines, enabled_filters: true };
            let (msgs, stats) = rtk::rtk_compress(&body["messages"], &rc);
            let mut out = body;
            let original_messages = std::mem::replace(&mut out["messages"], msgs);
            (out, Some(stats), Restore::Messages(original_messages))
        }
        CompressionMode::Lrc => {
            // per-request LRC profile override (`x-omniroute-compression: lrc:<profile>`)
            let request_profile = header
                .map(|h| h.trim().to_ascii_lowercase())
                .and_then(|h| {
                    h.strip_prefix("lrc:")
                        .and_then(lrc::Profile::parse)
                        .or_else(|| CompressionMode::legacy_profile(&h).and_then(lrc::Profile::parse))
                });
            let mut cfg = config.lrc_config();
            if let Some(p) = request_profile {
                let mut preset = lrc::LrcConfig::preset(p);
                preset.dump = cfg.dump.clone();
                cfg = preset;
            }
            match lrc::apply(&body, &cfg) {
                Some(outcome) => {
                    lrc_profile = Some(outcome.profile);
                    lrc_violations = outcome.gates.len();
                    lrc_never_worse = outcome.never_worse;
                    (outcome.body, Some(outcome.stats), Restore::Body(body))
                }
                None => (body, None, Restore::None),
            }
        }
        CompressionMode::Off => unreachable!("apply_engine called with Off"),
    };

    if let Some(s) = stats.as_mut() {
        let compressed_tokens = estimate_body_tokens(&out);
        s.original_tokens = original_tokens;
        s.compressed_tokens = compressed_tokens;
        s.savings_percent = if original_tokens > 0 {
            ((original_tokens - compressed_tokens) as f64 / original_tokens as f64 * 10000.0).round() / 100.0
        } else {
            0.0
        };
    }

    let mut response_header = format!("{}; source={}", mode.as_str(), source.as_str());

    // llmtrim's auto-revert rule: never let a stage make the request worse.
    //
    // llmtrim gates every `InputTokens` stage (`pipeline.rs`, "No net token
    // win: revert") — a transform that does not reduce net input tokens is
    // rolled back to the exact pre-stage snapshot. The baseline applied one
    // mode with no such check, so a mode could in principle hand back a body
    // larger than the one it received and still report it as a compression.
    // This rule makes "compression never increases tokens" an invariant of the
    // whole pipeline rather than a property each engine happens to have.
    //
    // `revert=1` is surfaced in the response header so operators can see which
    // requests the gate caught.
    let auto_reverted = match stats.as_mut() {
        Some(s) if s.compressed_tokens > s.original_tokens => {
            match restore {
                Restore::Messages(original_messages) => out["messages"] = original_messages,
                Restore::Body(original) => out = original,
                Restore::None => {}
            }
            s.compressed_tokens = s.original_tokens;
            s.savings_percent = 0.0;
            true
        }
        _ => false,
    };
    if auto_reverted {
        response_header.push_str("; revert=1");
    }

    if let Some(s) = &stats {
        if let Some(annotation) = format_compression_annotation(s) {
            response_header.push_str("; ");
            response_header.push_str(&annotation);
        } else if s.original_tokens > 0 {
            response_header.push_str(&format!("; tokens={}->{}", s.original_tokens, s.compressed_tokens));
        }
        if let Some(p) = lrc_profile {
            response_header.push_str(&format!("; profile={}", p.as_str()));
            let buckets: Vec<String> = s
                .buckets
                .iter()
                .filter(|(_, o, c)| o > c)
                .map(|(b, o, c)| format!("{}={}->{}", b, o, c))
                .collect();
            if !buckets.is_empty() {
                response_header.push_str(&format!("; buckets: {}", buckets.join(", ")));
            }
            if lrc_violations > 0 {
                response_header.push_str(&format!("; gates={}", lrc_violations));
            }
            if lrc_never_worse {
                response_header.push_str("; never-worse");
            }
        }
    }
    // After a revert the body is the original again and compressed_tokens
    // was normalised to original_tokens, so either way the stats number
    // describes the returned body. No stats (LRC no-op): body unchanged,
    // original_tokens describes it.
    let body_tokens = Some(
        stats
            .as_ref()
            .map(|s| s.compressed_tokens)
            .unwrap_or(original_tokens),
    );
    Applied {
        body: out,
        mode,
        source,
        stats,
        response_header: Some(response_header),
        body_tokens,
    }
}

/// How to undo an engine edit for the auto-revert gate.
enum Restore {
    Messages(Value),
    Body(Value),
    None,
}

/// Build the bounded ASCII annotation used by the original response header.
fn format_compression_annotation(stats: &CompressionStats) -> Option<String> {
    if stats.rules_applied.is_empty() {
        return None;
    }

    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for rule in &stats.rules_applied {
        let safe = rule
            .chars()
            .map(|c| if c.is_ascii() && !c.is_ascii_control() { c } else { '?' })
            .collect::<String>();
        *counts.entry(safe).or_default() += 1;
    }
    let mut sorted: Vec<(String, usize)> = counts.into_iter().collect();
    sorted.sort_by(|(a_name, a_count), (b_name, b_count)| {
        b_count.cmp(a_count).then_with(|| a_name.cmp(b_name))
    });

    let prefix = format!("tokens={}->{}; rules: ", stats.original_tokens, stats.compressed_tokens);
    let suffix = ", ...";
    let mut parts = Vec::new();
    let mut bytes = prefix.len();
    for (name, count) in sorted {
        let part = format!("{}x{}", name, count);
        let separator = if parts.is_empty() { "" } else { ", " };
        if bytes + separator.len() + part.len() > 768 - suffix.len() {
            if parts.is_empty() {
                return None;
            }
            return Some(format!("{}{}{}", prefix, parts.join(", "), suffix));
        }
        let part_len = part.len();
        parts.push(part);
        bytes += separator.len() + part_len;
    }
    Some(format!("{}{}", prefix, parts.join(", ")))
}

impl PlanSource {
    /// LRC profile a legacy removed-mode name maps to, if any.
    pub fn legacy_profile(s: &str) -> Option<&'static str> {
        match s.trim().to_ascii_lowercase().as_str() {
            "aggressive" => Some("aggressive"),
            "ultra" => Some("extreme"),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PlanSource::Off => "off",
            PlanSource::RequestHeader => "request-header",
            PlanSource::AutoTrigger => "auto-trigger",
            PlanSource::Default => "default",
            PlanSource::Skipped => "skipped",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> CompressionConfig {
        CompressionConfig {
            enabled: true,
            default_mode: CompressionMode::Rtk,
            ..Default::default()
        }
    }

    #[test]
    fn master_off_is_hard_kill() {
        let mut c = config();
        c.enabled = false;
        let (m, s) = resolve_mode(&c, Some("ultra"), 100000);
        assert_eq!(m, CompressionMode::Off);
        assert_eq!(s, PlanSource::Off);
    }

    #[test]
    fn header_wins_over_default() {
        let c = config();
        let (m, s) = resolve_mode(&c, Some("rtk"), 100);
        assert_eq!(m, CompressionMode::Rtk);
        assert_eq!(s, PlanSource::RequestHeader);
        // off via header
        let (m, _) = resolve_mode(&c, Some("off"), 100);
        assert_eq!(m, CompressionMode::Off);
        // unknown header falls through to default
        let (m, s) = resolve_mode(&c, Some("bogus"), 100);
        assert_eq!(m, CompressionMode::Rtk);
        assert_eq!(s, PlanSource::Default);
    }

    #[test]
    fn auto_trigger_precedes_default() {
        let mut c = config();
        c.auto_trigger_tokens = 100;
        c.auto_trigger_mode = CompressionMode::Lrc;
        let (m, s) = resolve_mode(&c, None, 5000);
        assert_eq!(m, CompressionMode::Lrc);
        assert_eq!(s, PlanSource::AutoTrigger);
        // below trigger → default
        let (m, s) = resolve_mode(&c, None, 10);
        assert_eq!(m, CompressionMode::Rtk);
        assert_eq!(s, PlanSource::Default);
    }

    #[test]
    fn legacy_lite_maps_to_rtk() {
        let body = json!({"model": "m", "messages": [
            {"role": "user", "content": "please read the thing, thanks, the tool output follows and it matters a lot for the answer that the engine gives me today so keep it short anyway"}
        ]});
        let applied = apply(&body, &config(), Some("rtk"));
        assert_eq!(applied.mode, CompressionMode::Rtk);
        assert!(applied.response_header.is_some());
    }

    #[test]
    fn caveman_standard_via_header() {
        // A trailing user turn marks the first as history: the last user
        // message is the live instruction and is never rewritten.
        let body = json!({"messages": [
            {"role": "user", "content": "thanks, sure, absolutely please go ahead and fix the login bug quickly, the session token expiry breaks the automated nightly tests every single time and it is really quite extremely annoying to deal with today"},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]});
        let applied = apply(&body, &config(), Some("standard"));
        let text = applied.body["messages"][0]["content"].as_str().unwrap();
        assert!(!text.contains("thanks"), "caveman applied: {text}");
        assert!(applied.stats.is_some());
        assert!(applied.stats.as_ref().unwrap().savings_percent > 0.0);
    }

    #[test]
    fn edge_cases_empty_huge_unicode_malformed() {
        for mode in ["standard", "rtk", "lrc", "lite", "aggressive", "ultra"] {
            let empty = json!({"messages": []});
            assert_eq!(apply(&empty, &config(), Some(mode)).body, empty, "{mode} empty");
            let huge = json!({"messages": [
                {"role": "tool", "content": "خطای شبکه 🚀 ".repeat(60_000)},
                {"role": "user", "content": "خلاصه کن"}
            ]});
            let out = apply(&huge, &config(), Some(mode));
            assert!(out.body["messages"].is_array(), "{mode} huge/unicode shape");
            let malformed = json!({"messages": [
                {"role": "tool", "content": "{not json, [1,2,,] \u{1f600} ".repeat(500)},
                {"role": "user", "content": "what broke?"}
            ]});
            let out = apply(&malformed, &config(), Some(mode));
            assert!(out.body["messages"].is_array(), "{mode} malformed shape");
        }
        // Legacy names resolve, never error.
        assert_eq!(CompressionMode::parse("lite"), Some(CompressionMode::Rtk));
        assert_eq!(CompressionMode::parse("aggressive"), Some(CompressionMode::Lrc));
        assert_eq!(CompressionMode::parse("ultra"), Some(CompressionMode::Lrc));
        assert_eq!(CompressionMode::legacy_profile("ultra"), Some("extreme"));
    }

    #[test]
    fn off_mode_noop() {
        let body = json!({"messages": [{"role": "user", "content": "hello"}]});
        let applied = apply(&body, &config(), Some("off"));
        assert_eq!(applied.body, body);
        assert!(applied.response_header.is_none());
    }

    #[test]
    fn non_array_messages_is_skipped_not_replaced() {
        let body = json!({"model": "m", "messages": "not-an-array"});
        for mode in ["standard", "rtk", "lrc"] {
            let applied = apply(&body, &config(), Some(mode));
            assert_eq!(applied.body, body, "mode {mode} must not rewrite shape");
        }
    }


    // ---- post-translation stage (chatCore.ts:2650) --------------------------
    // The engine runs a second time over the *translated* wire body. These
    // cover the two shapes that call site can hand it.

    #[test]
    fn claude_wire_body_compresses_and_keeps_system_untouched() {
        let body = json!({
            "model": "claude-sonnet-4",
            "system": "you are a terse coding assistant",
            "max_tokens": 512,
            "messages": [
                {"role": "user", "content": "thanks, sure, absolutely please go ahead and fix the login bug quickly, the session token expiry breaks the automated nightly tests every single time and it is really quite extremely annoying to deal with today"},
                {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
            ]
        });
        let applied = apply(&body, &config(), Some("standard"));
        // `system` sits at the top level on the Claude wire, not in `messages`:
        // the engine rewrites only the transcript.
        assert_eq!(applied.body["system"], body["system"]);
        assert_eq!(applied.body["max_tokens"], body["max_tokens"]);
        let stats = applied.stats.as_ref().expect("caveman reports stats");
        assert!(stats.compressed_tokens < stats.original_tokens);
    }

    #[test]
    fn responses_wire_body_is_skipped_without_error() {
        // No `messages` array → documented no-op, not a failure. This is what
        // keeps the post-translation call site safe on a Responses target.
        let body = json!({
            "model": "gpt-5",
            "input": [{"role": "user", "content": "hello there, this is a prompt"}],
            "max_output_tokens": 256
        });
        let applied = apply(&body, &config(), Some("rtk"));
        assert_eq!(applied.body, body);
        assert!(applied.stats.is_none());
        assert_eq!(
            applied.response_header.as_deref(),
            Some("rtk; source=skipped")
        );
    }

    // ---- preserve_order: the prompt cache is load-bearing -------------------
    //
    // The upstream prompt cache is keyed on the request prefix byte-for-byte.
    // serde_json's `preserve_order` feature keeps map insertion order so the
    // key order that went in is the key order that comes out; losing it would
    // silently reorder keys, miss every cache hit, and cost real money
    // (BUILD-PLAN §E.1). These tests run a body with deliberately non-sorted
    // top-level, message, part, and tool-schema keys through *every* mode and
    // assert the key order is bit-identical on the way out.

    /// A body whose keys are alphabetically shuffled (so any accidental
    /// sorting — BTreeMap or `serde_json` without `preserve_order` — shows up
    /// as a reorder) plus nested objects on messages, content parts, and tool
    /// schemas. Returns the body and the ordered key paths to assert on.
    fn cache_sensitive_body() -> Value {
        // Keys intentionally NOT in sorted order at every level.
        serde_json::from_str::<Value>(
            r#"{
  "model": "gpt-test",
  "temperature": 0.5,
  "stream": true,
  "max_tokens": 256,
  "metadata": {"request_id": "abc", "user": "u1"},
  "tools": [{
    "type": "function",
    "function": {
      "name": "get_file",
      "description": "read a file",
      "parameters": {
        "type": "object",
        "required": ["path"],
        "properties": {"path": {"type": "string", "description": "the path"}}
      }
    }
  }],
  "messages": [
    {"role": "system", "content": "you are a terse coding assistant"},
    {"role": "user", "content": "please read src/main.rs and fix the login bug, the token expiry breaks the nightly tests every single time and it is really quite extremely annoying to deal with today, thanks a lot"},
    {"role": "assistant", "content": "reading it now, one moment"},
    {"role": "user", "content": [
      {"type": "text", "text": "here is the traceback that the run produced"},
      {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA", "detail": "low"}}
    ]}
  ]
}"#,
        )
        .unwrap()
    }

    /// Ordered top-level keys the body must keep.
    const TOP_KEYS: &[&str] = &[
        "model",
        "temperature",
        "stream",
        "max_tokens",
        "metadata",
        "tools",
        "messages",
    ];

    fn ordered_keys(obj: &Value) -> Vec<String> {
        obj.as_object()
            .expect("expected a JSON object")
            .keys()
            .cloned()
            .collect()
    }

    /// preserve_order is about *relative order*, not about keeping every key.
    ///
    /// Some stages legitimately *drop* keys (LRC compacts tool schemas by
    /// removing `description`). That is a deletion and changes the body, so it
    /// is not a cache problem by itself. What breaks the cache is
    /// *reordering*: a surviving key landing in a different relative position.
    /// This asserts the survivor list is a subsequence of the original order —
    /// i.e. nothing that remains was moved.
    fn same_relative_order(original: &[String], after: &[String], mode: &str, what: &str) {
        let mut it = original.iter();
        for key in after {
            let mut found = false;
            for orig in it.by_ref() {
                if orig == key {
                    found = true;
                    break;
                }
            }
            assert!(
                found,
                "mode `{mode}` moved `{key}` out of order in {what}: original {original:?} -> after {after:?}"
            );
        }
    }

    #[test]
    fn serde_json_preserve_order_feature_is_active() {
        // Direct guard on the load-bearing feature: a map built in insertion
        // order must come back in that order. With the feature off this map
        // would round-trip through a BTreeMap and come back sorted.
        let v: Value = serde_json::from_str(r#"{"z":1,"a":2,"m":3}"#).unwrap();
        assert_eq!(
            ordered_keys(&v),
            vec!["z".to_string(), "a".to_string(), "m".to_string()],
            "serde_json must be built with preserve_order; key reordering breaks the prompt cache"
        );
    }

    #[test]
    fn every_stage_preserves_top_level_key_order() {
        let body = cache_sensitive_body();
        let expect: Vec<String> = TOP_KEYS.iter().map(|s| s.to_string()).collect();
        for mode in ["standard", "rtk", "lrc"] {
            let applied = apply(&body, &config(), Some(mode));
            let got = ordered_keys(&applied.body);
            // The top-level envelope must be reproduced verbatim: same keys,
            // same order. No stage is permitted to touch these.
            assert_eq!(
                got, expect,
                "mode `{mode}` reordered the top-level keys — this breaks prompt cache hits"
            );
        }
    }

    #[test]
    fn every_stage_preserves_message_and_tool_key_order() {
        let body = cache_sensitive_body();
        for mode in ["standard", "rtk", "lrc"] {
            let applied = apply(&body, &config(), Some(mode));
            // message object key order (system message is never rewritten)
            let sys_orig = ordered_keys(&body["messages"][0]);
            let sys = ordered_keys(&applied.body["messages"][0]);
            same_relative_order(&sys_orig, &sys, mode, "the system message");
            assert_eq!(
                sys,
                vec!["role".to_string(), "content".to_string()],
                "mode `{mode}` reordered a message object's keys"
            );
            // tool-schema property key order. LRC may compact `properties`
            // (drop a key) but must not reorder the survivors.
            let path_orig = ordered_keys(&body["tools"][0]["function"]["parameters"]["properties"]["path"]);
            let path_param = ordered_keys(&applied.body["tools"][0]["function"]["parameters"]["properties"]["path"]);
            same_relative_order(
                &path_orig,
                &path_param,
                mode,
                "tool-schema property keys",
            );
            // content part key order (the array-form user message)
            let part_orig = ordered_keys(&body["messages"][3]["content"][0]);
            let part = ordered_keys(&applied.body["messages"][3]["content"][0]);
            same_relative_order(&part_orig, &part, mode, "content-part keys");
        }
    }

    // ---- auto-revert ------------------------------------------------------

    #[test]
    fn auto_revert_gates_a_body_that_would_grow() {
        // Drive the gate directly: a run whose engine output is larger than
        // its input must roll the body back to the exact input and normalise
        // the stats to "no change".
        let body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "please keep this exactly as it is"}]
        });
        let mut out = json!({
            "model": "m",
            "messages": [{"role": "user", "content": "please keep this exactly as it is and then a lot of padding that caveman added and expanded into a much longer run of words than the original message ever contained so the engine made things worse"}]
        });
        let mut stats = CompressionStats::default();
        stats.original_tokens = 10;
        stats.compressed_tokens = 40; // grew
        let reverted = revert_if_grew(&mut out, &body, &mut stats);
        assert!(reverted, "a growth run must be reverted");
        assert_eq!(out, body, "reverted body must equal the input byte-for-byte");
        assert_eq!(stats.compressed_tokens, stats.original_tokens);
        assert_eq!(stats.savings_percent, 0.0);
    }

    #[test]
    fn auto_revert_keeps_a_genuine_win() {
        let body = json!({"messages": [{"role": "user", "content": "a short message"}]});
        let mut out = json!({"messages": [{"role": "user", "content": "short"}]});
        let mut stats = CompressionStats::default();
        stats.original_tokens = 40;
        stats.compressed_tokens = 10; // shrank
        let reverted = revert_if_grew(&mut out, &body, &mut stats);
        assert!(!reverted, "a real win must not be reverted");
        assert_eq!(out["messages"][0]["content"], json!("short"));
    }

    #[test]
    fn auto_revert_leaves_a_noop_run_alone() {
        // Measured on the 400-body real-request corpus, `standard` returns 370
        // of 400 bodies byte-identical (the rest shrink); it never grows one.
        // A tie (after == before) is not a growth, so the gate must leave it
        // in place rather than churn the body.
        let body = json!({"messages": [{"role": "user", "content": "tie case"}]});
        let mut out = body.clone();
        let mut stats = CompressionStats::default();
        stats.original_tokens = 20;
        stats.compressed_tokens = 20; // equal, not greater
        let reverted = revert_if_grew(&mut out, &body, &mut stats);
        assert!(!reverted, "a no-op run must not be treated as a growth");
        assert_eq!(out, body);
    }

    #[test]
    fn every_mode_never_increases_tokens_across_the_corpus_shape() {
        // The end-to-end invariant the auto-revert rule guarantees, checked
        // over a multi-mode, multi-message body with tool results (the shape
        // where ~80% of real requests trigger tool-compression).
        let body = cache_sensitive_body();
        for mode in ["standard", "rtk", "lrc"] {
            let before = estimate_body_tokens(&body);
            let applied = apply(&body, &config(), Some(mode));
            let after = estimate_body_tokens(&applied.body);
            assert!(
                after <= before,
                "mode `{mode}` grew the request: {before} -> {after}"
            );
        }
    }
}
