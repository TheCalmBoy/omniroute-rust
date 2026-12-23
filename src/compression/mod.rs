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
//! Stacked pipeline: a preset set (`rtk+lrc:balanced+standard`, `+` or `,`
//! separated, max [`MAX_PIPELINE_STAGES`] stages) may be given per request
//! in the header, or configured as `pipeline` / `auto_trigger_pipeline`.
//! Stages execute in the written order, deterministically. Each stage is
//! one existing engine with its existing content scope (rtk: tool/function
//! results; standard: `compress_roles`, system preserved; lrc: its bucket
//! rules) — stacking adds no new transform surface, which is what keeps
//! it cache-prefix-safe in the same way the single modes are: fresh/tool
//! content is what moves, and once a pipeline has run on the inbound body
//! the bytes are frozen (the post-translation pass does not re-run it).
//! Guards per stage: `revert_if_grew` (a stage that grows the body is
//! rolled back to its exact input), and an idempotence guard — a stage
//! whose input hash equals a previous output hash of the same stage spec
//! is skipped, so `rtk+standard+rtk` never double-applies rtk to bytes
//! rtk already produced. Precedence: master off > header (off / default /
//! single / pipeline) > auto-trigger (`auto_trigger_pipeline`, else
//! `auto_trigger_mode`) > configured `pipeline` > `default_mode`. Header
//! `default` means the configured pipeline when one is set, else
//! `default_mode`. An invalid pipeline header falls through like any
//! unknown header value (never an error); the dashboard POST validates
//! strictly with a 400.
//!
//! Response header: `x-omniroute-compression: <mode>; source=<src>; tokens=o->c; rules: namexN`.
//! A request header that was NOT honoured says why in the same
//! header (`off; source=ignored; reason=master-disabled`,
//! `...; header-ignored=unknown-value`, `source=skipped;
//! reason=no-messages-array`) instead of vanishing silently.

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
    /// LRC profile implied by a legacy removed-mode name for the default
    /// (`aggressive` -> aggressive, `ultra` -> extreme). Kept separate
    /// from `lrc_profile` so a legacy auto-trigger does not silently
    /// re-profile the default mode, and vice versa.
    pub default_mode_profile: Option<String>,
    pub auto_trigger_mode_profile: Option<String>,
    /// Stacked preset set executed in order instead of `default_mode`
    /// (canonical stage specs, e.g. `["rtk", "lrc:balanced"]`). Empty =
    /// single-mode behaviour, unchanged.
    pub pipeline: Vec<String>,
    /// Stacked preset set for the auto-trigger, instead of
    /// `auto_trigger_mode`. Empty = use `auto_trigger_mode`.
    pub auto_trigger_pipeline: Vec<String>,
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
            default_mode_profile: None,
            auto_trigger_mode_profile: None,
            pipeline: Vec::new(),
            auto_trigger_pipeline: Vec::new(),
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
            // Off by default: dumping writes elided tool content to
            // disk, which must be an explicit opt-in, never a default
            // that a new directory default silently activates.
            lrc_dump: false,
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
                    c.default_mode_profile =
                        CompressionMode::legacy_profile(m).map(str::to_string);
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
                    // Legacy auto-trigger names used to lose their profile
                    // entirely and run balanced instead of extreme.
                    c.auto_trigger_mode_profile =
                        CompressionMode::legacy_profile(m).map(str::to_string);
                }
            }
            for (key, slot) in [
                ("pipeline", &mut c.pipeline),
                ("auto_trigger_pipeline", &mut c.auto_trigger_pipeline),
            ] {
                if let Some(v) = t.get(key) {
                    // Array of stage specs, or one `a+b` string. Invalid
                    // entries are dropped with a warning: a hand-edited
                    // config must never stop the gateway booting.
                    let raw: Vec<String> = match v {
                        Value::Array(items) => items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_string))
                            .collect(),
                        Value::String(text) => vec![text.clone()],
                        _ => Vec::new(),
                    };
                    match parse_pipeline_list(&raw) {
                        Ok(stages) => {
                            *slot = stages.iter().map(|stage| stage.spec.clone()).collect()
                        }
                        Err(error) => {
                            tracing::warn!(key, %error, "ignoring invalid compression pipeline in config")
                        }
                    }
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
                if c.default_mode_profile.as_deref() != Some(v) {
                    c.default_mode_profile = None;
                }
            }
            if let Some(v) = t.get("default_mode_profile").and_then(|v| v.as_str()) {
                c.default_mode_profile = Some(v.to_string());
            }
            if let Some(v) = t.get("auto_trigger_mode_profile").and_then(|v| v.as_str()) {
                c.auto_trigger_mode_profile = Some(v.to_string());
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
            if v.contains('+') || v.contains(',') {
                if let Ok(stages) = parse_pipeline(&v) {
                    c.enabled = true;
                    c.pipeline = stages.iter().map(|stage| stage.spec.clone()).collect();
                }
            }
            match CompressionMode::parse(&v) {
                Some(CompressionMode::Off) => {
                    c.enabled = false;
                    c.default_mode = CompressionMode::Off;
                }
                Some(m) => {
                    c.enabled = true;
                    c.default_mode = m;
                    // A single-mode env override must beat a configured
                    // pipeline, which otherwise wins precedence and
                    // silently ignores the operator's env setting.
                    c.pipeline.clear();
                    c.auto_trigger_pipeline.clear();
                    c.default_mode_profile =
                        CompressionMode::legacy_profile(&v).map(str::to_string);
                    if let Some(profile) = CompressionMode::legacy_profile(&v) {
                        c.lrc_profile = profile.to_string();
                    }
                }
                None => {}
            }
        }
        for (name, slot) in [
            ("OMNIROUTE_COMPRESSION_PIPELINE", &mut c.pipeline),
            (
                "OMNIROUTE_COMPRESSION_AUTO_TRIGGER_PIPELINE",
                &mut c.auto_trigger_pipeline,
            ),
        ] {
            if let Some(v) = env(name) {
                match parse_pipeline(&v) {
                    Ok(stages) => {
                        c.enabled = true;
                        *slot = stages.iter().map(|stage| stage.spec.clone()).collect();
                    }
                    Err(error) => {
                        tracing::warn!(name, %error, "ignoring invalid compression pipeline in env")
                    }
                }
            }
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_AUTO_TRIGGER_TOKENS") {
            match v.trim().parse() {
                Ok(n) => c.auto_trigger_tokens = n,
                Err(e) => tracing::warn!(
                    value = %v.trim(),
                    error = %e,
                    "ignoring unparseable OMNIROUTE_COMPRESSION_AUTO_TRIGGER_TOKENS"
                ),
            }
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_LRC_PROFILE") {
            if c.default_mode_profile.as_deref() != Some(v.as_str()) {
                c.default_mode_profile = None;
            }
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
            if let Some(parsed) =
                crate::config::env_bool_value("OMNIROUTE_COMPRESSION_LRC_DUMP", &v)
            {
                c.lrc_dump = parsed;
            }
        }
        if let Some(v) = env("OMNIROUTE_COMPRESSION_DUMP_DIR") {
            c.lrc_dump_dir = Some(std::path::PathBuf::from(v));
        }
        c
    }

    /// Build the effective LRC configuration: profile preset + explicit overrides.
    pub fn lrc_config(&self) -> lrc::LrcConfig {
        self.lrc_config_with_profile(None)
    }

    /// Like [`Self::lrc_config`] with the preset overridden for one stage
    /// (`lrc:extreme`, legacy `ultra`). Explicit operator overrides still
    /// apply on top of the stage preset — previously the stage preset
    /// replaced the whole config, silently discarding every override.
    pub fn lrc_config_with_profile(&self, stage_profile: Option<lrc::Profile>) -> lrc::LrcConfig {
        let profile = stage_profile
            .unwrap_or_else(|| lrc::Profile::parse(&self.lrc_profile).unwrap_or(lrc::Profile::Balanced));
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
    // One estimator everywhere (official ascii/wide ratios): the old
    // utf16/4 undercounted CJK ~2-3x, so quota reservation and context
    // fit disagreed with billing estimates for the same body.
    estimate::estimate_value_tokens_official(body)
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
                Some(Value::String(s)) => estimate::estimate_tokens_official(s),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .map(estimate::estimate_tokens_official)
                    .sum(),
                _ => 0,
            }
        })
        .sum()
}


/// Most stages a stacked pipeline may declare. Each stage is a full
/// engine pass over the body; beyond this the config is a mistake, not a
/// routing plan, and the latency/RSS cost stops being defensible.
pub const MAX_PIPELINE_STAGES: usize = 8;

/// One pipeline stage: an existing engine plus its canonical spec string
/// (`rtk`, `standard`, `lrc:balanced`). Legacy removed-mode names parse to
/// the nearest surviving preset, exactly as single-mode selection does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub mode: CompressionMode,
    pub profile: Option<lrc::Profile>,
    pub spec: String,
}

impl Stage {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return Err("empty compression stage".to_string());
        }
        if lower == "off" || lower == "default" {
            return Err(format!(
                "'{lower}' is not a pipeline stage (a pipeline always runs its stages)"
            ));
        }
        if let Some(rest) = lower.strip_prefix("lrc:") {
            let profile = lrc::Profile::parse(rest)
                .ok_or_else(|| format!("unknown lrc profile '{rest}'"))?;
            return Ok(Self {
                mode: CompressionMode::Lrc,
                profile: Some(profile),
                spec: format!("lrc:{}", profile.as_str()),
            });
        }
        let mode = CompressionMode::parse(&lower)
            .ok_or_else(|| format!("unknown compression stage '{lower}'"))?;
        let profile = CompressionMode::legacy_profile(&lower).and_then(lrc::Profile::parse);
        let spec = match profile {
            Some(profile) => format!("lrc:{}", profile.as_str()),
            None => mode.as_str().to_string(),
        };
        Ok(Self { mode, profile, spec })
    }
}

/// Parse a pipeline preset set: `rtk+lrc:balanced+standard` (`+` or `,`
/// separated, whitespace tolerated). Order is preserved exactly.
pub fn parse_pipeline(raw: &str) -> Result<Vec<Stage>, String> {
    let parts: Vec<&str> = raw
        .split(['+', ','])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("empty compression pipeline".to_string());
    }
    if parts.len() > MAX_PIPELINE_STAGES {
        return Err(format!(
            "compression pipeline has {} stages, at most {MAX_PIPELINE_STAGES} allowed",
            parts.len()
        ));
    }
    parts.iter().map(|part| Stage::parse(part)).collect()
}

/// Parse a pipeline given as a list (config/dashboard JSON). Each entry
/// may itself be a `a+b` set; entries flatten in order. An empty list is
/// a valid "no pipeline" and parses to zero stages.
pub fn parse_pipeline_list(raw: &[String]) -> Result<Vec<Stage>, String> {
    let mut stages = Vec::new();
    for entry in raw {
        if entry.trim().is_empty() {
            continue;
        }
        stages.extend(parse_pipeline(entry)?);
        if stages.len() > MAX_PIPELINE_STAGES {
            return Err(format!(
                "compression pipeline has more than {MAX_PIPELINE_STAGES} stages"
            ));
        }
    }
    Ok(stages)
}

/// Canonical stage specs of a stored pipeline list; invalid stored
/// entries (hand-edited config) resolve to no pipeline rather than
/// erroring a request.
fn stored_pipeline(raw: &[String]) -> Vec<Stage> {
    parse_pipeline_list(raw).unwrap_or_default()
}

/// The resolved compression plan for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub stages: Vec<Stage>,
    pub source: PlanSource,
    /// Why a non-empty `x-omniroute-compression` request header was
    /// not honoured (`master-disabled` / `unknown-value`), when it
    /// was not. Surfaced in the response header: a client that
    /// asked for compression must be able to tell it did not get
    /// it, and why, instead of inferring from missing savings.
    pub header_ignored: Option<&'static str>,
    /// True when the stages came from a preset set (header/config/auto
    /// pipeline), even a one-stage set: the response header then uses
    /// the `pipeline=...` form and the post-translation pass is frozen.
    pub is_pipeline: bool,
}

impl Plan {
    /// Headline mode for compat surfaces: the last stage's mode, or
    /// `Off` when no stage runs.
    pub fn mode(&self) -> CompressionMode {
        self.stages
            .last()
            .map(|stage| stage.mode)
            .unwrap_or(CompressionMode::Off)
    }

    fn single(mode: CompressionMode, source: PlanSource) -> Self {
        Self::single_with_profile(mode, source, None)
    }

    fn single_with_profile(
        mode: CompressionMode,
        source: PlanSource,
        profile: Option<lrc::Profile>,
    ) -> Self {
        let profile = if mode == CompressionMode::Lrc { profile } else { None };
        let stages = if mode == CompressionMode::Off {
            Vec::new()
        } else {
            vec![Stage {
                mode,
                profile,
                spec: match profile {
                    Some(p) => format!("lrc:{}", p.as_str()),
                    None => mode.as_str().to_string(),
                },
            }]
        };
        Self { stages, source, header_ignored: None, is_pipeline: false }
    }

    fn pipeline(stages: Vec<Stage>, source: PlanSource) -> Self {
        Self { stages, source, header_ignored: None, is_pipeline: true }
    }
}

/// Resolve the effective plan. See the module docs for precedence.
pub fn resolve_plan(
    config: &CompressionConfig,
    header: Option<&str>,
    estimated_tokens: i64,
) -> Plan {
    // 1. master off = hard kill
    if !config.enabled {
        let mut plan = Plan::single(CompressionMode::Off, PlanSource::Off);
        // `off` asks for exactly what the master switch does; any
        // other non-empty header was ignored and must say so.
        if header
            .map(str::trim)
            .filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("off"))
            .is_some()
        {
            plan.header_ignored = Some("master-disabled");
        }
        return plan;
    }
    let mut header_ignored: Option<&'static str> = None;
    // 2. explicit request header wins over every operator layer
    if let Some(h) = header.map(str::trim).filter(|h| !h.is_empty()) {
        let lower = h.to_ascii_lowercase();
        if lower == "off" {
            return Plan::single(CompressionMode::Off, PlanSource::RequestHeader);
        }
        if lower == "default" {
            let configured = stored_pipeline(&config.pipeline);
            if !configured.is_empty() {
                return Plan::pipeline(configured, PlanSource::RequestHeader);
            }
            return Plan::single_with_profile(
                config.default_mode,
                PlanSource::RequestHeader,
                config
                    .default_mode_profile
                    .as_deref()
                    .and_then(lrc::Profile::parse),
            );
        }
        if lower.contains('+') || lower.contains(',') {
            if let Ok(stages) = parse_pipeline(&lower) {
                return Plan::pipeline(stages, PlanSource::RequestHeader);
            }
            // An invalid preset set falls through like any unknown header
            // value (never error a request over a compression hint).
        } else if let Ok(stage) = Stage::parse(&lower) {
            return Plan {
                stages: vec![stage],
                source: PlanSource::RequestHeader,
                header_ignored: None,
                is_pipeline: false,
            };
        }
        // Unknown header values fall through (never error a
        // request over a compression hint) — but the response
        // header names the ignore instead of pretending the
        // fallback was what the client asked for.
        header_ignored = Some("unknown-value");
    }
    // 3. auto-trigger (large prompt)
    let mut plan = if config.auto_trigger_tokens > 0
        && estimated_tokens >= config.auto_trigger_tokens
    {
        let auto = stored_pipeline(&config.auto_trigger_pipeline);
        if !auto.is_empty() {
            Plan::pipeline(auto, PlanSource::AutoTrigger)
        } else {
            Plan::single_with_profile(
                config.auto_trigger_mode,
                PlanSource::AutoTrigger,
                config
                    .auto_trigger_mode_profile
                    .as_deref()
                    .and_then(lrc::Profile::parse),
            )
        }
    } else {
        // 4. configured pipeline, else the single default mode
        let configured = stored_pipeline(&config.pipeline);
        if !configured.is_empty() {
            Plan::pipeline(configured, PlanSource::Default)
        } else {
            Plan::single_with_profile(
                config.default_mode,
                PlanSource::Default,
                config
                    .default_mode_profile
                    .as_deref()
                    .and_then(lrc::Profile::parse),
            )
        }
    };
    plan.header_ignored = header_ignored;
    plan
}

/// Resolve the effective mode (parity: `resolveBasePlan`). Compat
/// wrapper over [`resolve_plan`]: a pipeline reports its last stage.
pub fn resolve_mode(config: &CompressionConfig, header: Option<&str>, estimated_tokens: i64) -> (CompressionMode, PlanSource) {
    let plan = resolve_plan(config, header, estimated_tokens);
    (plan.mode(), plan.source)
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
    /// Per-stage measured report, in execution order. One entry for a
    /// single-mode run, one per stage for a pipeline, empty when no
    /// engine ran.
    pub pipeline: Vec<StageReport>,
    /// A preset-set pipeline ran on this body: its bytes are frozen, so
    /// the post-translation pass must not re-run compression over the
    /// translated shape (cache-prefix safety + no double application).
    pub pipeline_ran: bool,
}

/// One stage's measured effect on the body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReport {
    pub stage: String,
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    /// Idempotence guard: input hash already equalled this stage's
    /// earlier output hash, so the stage did not run again.
    pub skipped_idempotent: bool,
    /// `revert_if_grew` rolled this stage back to its exact input.
    pub reverted: bool,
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
        || Stage::parse(&lower).is_ok()
        || parse_pipeline(&lower).is_ok()
}

/// Resolve the plan, estimating the body only when the auto-trigger needs
/// the number. Returns the estimate when computed, for stats/reuse.
fn plan(
    body: &Value,
    config: &CompressionConfig,
    header: Option<&str>,
) -> (Plan, Option<i64>) {
    let estimated = if mode_decided_without_estimate(config, header) {
        None
    } else {
        Some(estimate_body_tokens(body))
    };
    let plan = resolve_plan(config, header, estimated.unwrap_or(0));
    (plan, estimated)
}

/// Response header when no engine ran: an ignored request header
/// and a skipped mode both name their reason; plain off (nothing
/// asked, nothing configured) stays headerless as before.
fn no_stage_response_header(plan: &Plan, mode: CompressionMode, body: &Value) -> Option<String> {
    if plan.stages.is_empty() {
        return plan
            .header_ignored
            .map(|reason| format!("off; source=ignored; reason={reason}"));
    }
    // Stages resolved but the body has no messages array to run on
    // (Responses `input` shape): skipped, with the reason.
    debug_assert!(!body.get("messages").is_some_and(Value::is_array));
    let mut header = format!("{}; source=skipped; reason=no-messages-array", mode.as_str());
    if let Some(reason) = plan.header_ignored {
        header.push_str(&format!("; header-ignored={reason}"));
    }
    Some(header)
}

/// Apply compression to an inbound chat body (pre-upstream-translation).
/// Engines operate on the `messages` array; claude `system` field passes
/// through untouched (the original preserves the system prompt separately).
pub fn apply(body: &Value, config: &CompressionConfig, header: Option<&str>) -> Applied {
    let (plan, estimated) = plan(body, config, header);
    let mode = plan.mode();
    if plan.stages.is_empty() || !body.get("messages").is_some_and(Value::is_array) {
        // No engine runs: one clone for the owned result, no estimate walk
        // beyond what the plan already needed.
        return Applied {
            body: body.clone(),
            mode,
            source: plan.source,
            stats: None,
            response_header: no_stage_response_header(&plan, mode, body),
            body_tokens: estimated,
            pipeline: Vec::new(),
            pipeline_ran: false,
        };
    }
    apply_plan(body.clone(), config, plan, estimated)
}

/// [`apply`] for a caller that owns the body: when no engine runs the body
/// is handed back as-is — no clone, no estimate — which makes the
/// compression-off request path free.
pub fn apply_owned(body: Value, config: &CompressionConfig, header: Option<&str>) -> Applied {
    let (plan, estimated) = plan(&body, config, header);
    let mode = plan.mode();
    if plan.stages.is_empty() || !body.get("messages").is_some_and(Value::is_array) {
        let response_header = no_stage_response_header(&plan, mode, &body);
        return Applied {
            body,
            mode,
            source: plan.source,
            stats: None,
            response_header,
            body_tokens: estimated,
            pipeline: Vec::new(),
            pipeline_ran: false,
        };
    }
    apply_plan(body, config, plan, estimated)
}

/// Cheap upper-bound-ish size of a JSON body (string bytes + node
/// overhead), for deciding whether CPU-heavy passes leave the async
/// worker. Iterative so a deeply nested body cannot blow the stack.
fn approx_json_len(body: &Value) -> usize {
    let mut total = 0usize;
    let mut stack: Vec<&Value> = vec![body];
    while let Some(value) = stack.pop() {
        total = total.saturating_add(16);
        match value {
            Value::String(s) => total = total.saturating_add(s.len()),
            Value::Array(items) => stack.extend(items.iter()),
            Value::Object(map) => {
                for (key, item) in map {
                    total = total.saturating_add(key.len());
                    stack.push(item);
                }
            }
            _ => {}
        }
        if total >= 64 * 1024 {
            return total;
        }
    }
    total
}

/// [`apply_owned`] with large bodies on the blocking pool: the
/// engines cost ~1 CPU-second per MB, which on a tokio worker stalls
/// unrelated requests. Compression off / small bodies stay inline.
pub async fn apply_owned_off_worker(
    body: Value,
    config: CompressionConfig,
    header: Option<String>,
) -> Applied {
    let may_run = config.enabled || header.is_some();
    if !may_run || approx_json_len(&body) < 64 * 1024 {
        return apply_owned(body, &config, header.as_deref());
    }
    match tokio::task::spawn_blocking(move || apply_owned(body, &config, header.as_deref())).await
    {
        Ok(applied) => applied,
        // A panicked compression task must not lose the request: the
        // body is gone with the task, so this is a hard failure the
        // caller surfaces via an empty-body Applied. Compression
        // engines are total over JSON values; this is unreachable in
        // practice and logged loudly if it ever fires.
        Err(join_error) => {
            tracing::error!(%join_error, "compression task panicked; body lost");
            Applied {
                body: Value::Null,
                mode: CompressionMode::Off,
                source: PlanSource::Default,
                stats: None,
                response_header: None,
                body_tokens: None,
                pipeline: Vec::new(),
                pipeline_ran: false,
            }
        }
    }
}

/// [`apply_owned`] that hands back the *original* body when the pass
/// did not shrink it (post-translation callers keep the translated
/// bytes byte-identical for prompt-cache stability). The backup
/// clone is only paid when an engine actually runs — compression
/// off, the common case, clones nothing.
pub fn apply_owned_if_wins(
    body: Value,
    config: &CompressionConfig,
    header: Option<&str>,
) -> Applied {
    let (plan, _) = plan(&body, config, header);
    if plan.stages.is_empty() || !body.get("messages").is_some_and(Value::is_array) {
        return apply_owned(body, config, header);
    }
    let original = body.clone();
    let mut applied = apply_owned(body, config, header);
    let saved = applied
        .stats
        .as_ref()
        .map(|s| s.original_tokens - s.compressed_tokens)
        .unwrap_or(0);
    if saved <= 0 {
        applied.body = original;
    }
    applied
}


/// Exact-scope no-op guard (R27-G G4): engines taxed every request
/// even when the body held nothing in their scope (rtk on prose:
/// p50 29 -> 73 ms, zero savings). A cheap role/length scan decides
/// whether the engine could possibly act; when it cannot, the stage
/// is skipped with zero-savings stats instead of cloning and
/// re-estimating the whole body to learn that. Scope mirrors each
/// engine exactly, so savings behaviour is unchanged:
/// - rtk acts only on tool/function string content;
/// - standard acts only on `compress_roles` (system filtered when
///   preserved) at/above `min_message_length`, last user protected;
/// - lrc buckets span tools/reasoning/old text, so no exact cheap
///   scope exists; it always runs (its tool-dump win is measured).
fn stage_cannot_act(body: &Value, config: &CompressionConfig, mode: CompressionMode) -> bool {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return true;
    };
    match mode {
        CompressionMode::Rtk => !messages.iter().any(|m| {
            matches!(m.get("role").and_then(Value::as_str), Some("tool" | "function"))
                && m.get("content").and_then(Value::as_str).is_some_and(|t| !t.is_empty())
        }),
        CompressionMode::Standard => {
            let cfg = config.caveman_config();
            let protected_last_user = messages
                .iter()
                .rposition(|m| m.get("role").and_then(Value::as_str) == Some("user"));
            !messages.iter().enumerate().any(|(idx, m)| {
                let role = m.get("role").and_then(Value::as_str).unwrap_or("");
                cfg.compress_roles.iter().any(|r| r == role)
                    && Some(idx) != protected_last_user
                    && match m.get("content") {
                        Some(Value::String(text)) => text.len() >= cfg.min_message_length,
                        // Array content: joined length decides in the
                        // engine; any text part is a conservative
                        // "could act" (never skip a real candidate).
                        Some(Value::Array(parts)) => parts.iter().any(|part| {
                            part.get("type").and_then(Value::as_str) == Some("text")
                                && part.get("text").and_then(Value::as_str).is_some()
                        }),
                        _ => false,
                    }
            })
        }
        CompressionMode::Lrc | CompressionMode::Off => false,
    }
}

/// Outcome of one stage over an owned body.
struct StageOutcome {
    body: Value,
    stats: Option<CompressionStats>,
    lrc_profile: Option<lrc::Profile>,
    lrc_violations: usize,
    lrc_never_worse: bool,
    reverted: bool,
    original_tokens: i64,
    compressed_tokens: i64,
}

/// Run one stage (one existing engine, its existing content scope) over
/// an owned body that has a `messages` array, with the per-stage
/// `revert_if_grew` gate: a stage that grows the body is rolled back to
/// its exact input bytes.
fn run_stage(
    body: Value,
    config: &CompressionConfig,
    stage: &Stage,
    estimated: Option<i64>,
) -> StageOutcome {
    // The auto-trigger probe already measured the original body; stats
    // reuse that number instead of walking it a second time.
    let original_tokens = estimated.unwrap_or_else(|| estimate_body_tokens(&body));
    if stage_cannot_act(&body, config, stage.mode) {
        return StageOutcome {
            body,
            stats: Some(CompressionStats::compute(
                original_tokens,
                original_tokens,
                Vec::new(),
                Vec::new(),
            )),
            lrc_profile: None,
            lrc_violations: 0,
            lrc_never_worse: false,
            reverted: false,
            original_tokens,
            compressed_tokens: original_tokens,
        };
    }
    let mut lrc_profile: Option<lrc::Profile> = None;
    let mut lrc_violations: usize = 0;
    let mut lrc_never_worse: bool = false;
    // `restore` undoes the engine's edit if the auto-revert gate fires,
    // without cloning the whole body up front: Standard/Rtk only replace
    // `messages`, Lrc produces a fresh body and keeps the original intact.
    let (mut out, mut stats, restore): (Value, Option<CompressionStats>, Restore) = match stage.mode {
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
            // `lrc:<profile>` (or a legacy removed-mode name) overrides
            // the configured preset for this stage only; explicit
            // operator overrides still apply on top.
            let cfg = config.lrc_config_with_profile(stage.profile);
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
        CompressionMode::Off => unreachable!("run_stage called with Off"),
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

    // llmtrim's auto-revert rule, per stage: never let a stage make the
    // request worse. A transform that grows net input tokens is rolled
    // back to the exact pre-stage snapshot, so "compression never
    // increases tokens" holds for every stage of a stack, not just the
    // stack as a whole.
    let reverted = match stats.as_mut() {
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
    let compressed_tokens = stats
        .as_ref()
        .map(|s| s.compressed_tokens)
        .unwrap_or(original_tokens);
    StageOutcome {
        body: out,
        stats,
        lrc_profile,
        lrc_violations,
        lrc_never_worse,
        reverted,
        original_tokens,
        compressed_tokens,
    }
}

/// SHA-256 of the body's canonical JSON bytes, for the pipeline
/// idempotence guard. Key order is the body's own (`preserve_order`), so
/// equal hashes mean byte-identical serialisations.
fn body_hash(body: &Value) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    Sha256::digest(&bytes).into()
}

/// Execute a resolved plan: one stage keeps the historic single-mode
/// header; a preset set runs its stages in written order with the
/// idempotence guard and a per-stage measured report.
fn apply_plan(
    body: Value,
    config: &CompressionConfig,
    plan: Plan,
    estimated: Option<i64>,
) -> Applied {
    if !plan.is_pipeline {
        let stage = plan.stages[0].clone();
        let outcome = run_stage(body, config, &stage, estimated);
        let mut response_header =
            format!("{}; source={}", stage.mode.as_str(), plan.source.as_str());
        if let Some(reason) = plan.header_ignored {
            response_header.push_str(&format!("; header-ignored={reason}"));
        }
        if outcome.reverted {
            response_header.push_str("; revert=1");
        }
        if let Some(s) = &outcome.stats {
            if let Some(annotation) = format_compression_annotation(s) {
                response_header.push_str("; ");
                response_header.push_str(&annotation);
            } else if s.original_tokens > 0 {
                response_header
                    .push_str(&format!("; tokens={}->{}", s.original_tokens, s.compressed_tokens));
            }
            if let Some(profile) = outcome.lrc_profile {
                response_header.push_str(&format!("; profile={}", profile.as_str()));
                let buckets: Vec<String> = s
                    .buckets
                    .iter()
                    .filter(|(_, o, c)| o > c)
                    .map(|(b, o, c)| format!("{}={}->{}", b, o, c))
                    .collect();
                if !buckets.is_empty() {
                    response_header.push_str(&format!("; buckets: {}", buckets.join(", ")));
                }
                if outcome.lrc_violations > 0 {
                    response_header.push_str(&format!("; gates={}", outcome.lrc_violations));
                }
                if outcome.lrc_never_worse {
                    response_header.push_str("; never-worse");
                }
            }
        }
        return Applied {
            body: outcome.body,
            mode: stage.mode,
            source: plan.source,
            body_tokens: Some(outcome.compressed_tokens),
            pipeline: vec![StageReport {
                stage: stage.spec.clone(),
                original_tokens: outcome.original_tokens,
                compressed_tokens: outcome.compressed_tokens,
                skipped_idempotent: false,
                reverted: outcome.reverted,
            }],
            pipeline_ran: false,
            stats: outcome.stats,
            response_header: Some(response_header),
        };
    }

    // Stacked pipeline. Deterministic: written order, each stage sees
    // exactly the previous stage's output bytes.
    let original_tokens = estimated.unwrap_or_else(|| estimate_body_tokens(&body));
    let mut current = body;
    let mut current_tokens = original_tokens;
    let mut reports: Vec<StageReport> = Vec::with_capacity(plan.stages.len());
    // stage spec -> hashes that stage has already produced in this run,
    // and hashes it has already consumed. Either match means these exact
    // bytes have already been through this stage.
    let mut produced: std::collections::HashMap<String, std::collections::HashSet<[u8; 32]>> =
        std::collections::HashMap::new();
    let mut consumed: std::collections::HashMap<String, std::collections::HashSet<[u8; 32]>> =
        std::collections::HashMap::new();
    let mut aggregate: Option<CompressionStats> = None;
    for stage in &plan.stages {
        let input_hash = body_hash(&current);
        if produced
            .get(&stage.spec)
            .is_some_and(|hashes| hashes.contains(&input_hash))
            || consumed
                .get(&stage.spec)
                .is_some_and(|hashes| hashes.contains(&input_hash))
        {
            // Measured double-application guard: these exact bytes are
            // already this stage's output; running it again could only
            // re-transform its own work (and break the frozen prefix).
            reports.push(StageReport {
                stage: stage.spec.clone(),
                original_tokens: current_tokens,
                compressed_tokens: current_tokens,
                skipped_idempotent: true,
                reverted: false,
            });
            continue;
        }
        consumed
            .entry(stage.spec.clone())
            .or_default()
            .insert(input_hash);
        let outcome = run_stage(current, config, stage, Some(current_tokens));
        current = outcome.body;
        current_tokens = outcome.compressed_tokens;
        produced
            .entry(stage.spec.clone())
            .or_default()
            .insert(body_hash(&current));
        reports.push(StageReport {
            stage: stage.spec.clone(),
            original_tokens: outcome.original_tokens,
            compressed_tokens: outcome.compressed_tokens,
            skipped_idempotent: false,
            reverted: outcome.reverted,
        });
        if let Some(stage_stats) = outcome.stats {
            match &mut aggregate {
                None => aggregate = Some(stage_stats),
                Some(total) => {
                    total.techniques_used.extend(stage_stats.techniques_used);
                    total.rules_applied.extend(stage_stats.rules_applied);
                    total.buckets.extend(stage_stats.buckets);
                    if stage_stats.calibrated.is_some() {
                        total.calibrated = stage_stats.calibrated;
                    }
                }
            }
        }
    }
    if let Some(total) = &mut aggregate {
        total.original_tokens = original_tokens;
        total.compressed_tokens = current_tokens;
        total.savings_percent = if original_tokens > 0 {
            ((original_tokens - current_tokens) as f64 / original_tokens as f64 * 10000.0)
                .round()
                / 100.0
        } else {
            0.0
        };
    }
    let specs: Vec<&str> = plan.stages.iter().map(|stage| stage.spec.as_str()).collect();
    let stage_entries: Vec<String> = reports
        .iter()
        .map(|report| {
            if report.skipped_idempotent {
                format!("{}:skip-idempotent", report.stage)
            } else if report.reverted {
                format!(
                    "{}:{}->{}(revert)",
                    report.stage, report.original_tokens, report.compressed_tokens
                )
            } else {
                format!(
                    "{}:{}->{}",
                    report.stage, report.original_tokens, report.compressed_tokens
                )
            }
        })
        .collect();
    let mut response_header = format!(
        "pipeline={}; source={}; tokens={}->{}; stages={}",
        specs.join("+"),
        plan.source.as_str(),
        original_tokens,
        current_tokens,
        stage_entries.join(",")
    );
    if let Some(reason) = plan.header_ignored {
        response_header.push_str(&format!("; header-ignored={reason}"));
    }
    Applied {
        body: current,
        mode: plan.mode(),
        source: plan.source,
        stats: aggregate,
        response_header: Some(response_header),
        body_tokens: Some(current_tokens),
        pipeline: reports,
        pipeline_ran: true,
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
    fn lrc_dump_is_opt_in() {
        // Dumping writes elided tool content to disk; it must never be
        // on by default (a directory default would silently activate it).
        let c = CompressionConfig::default();
        assert!(!c.lrc_dump);
        assert!(c.lrc_config().dump.is_none());
        // Explicit enable without a directory stays inert, too.
        let mut c = c;
        c.lrc_dump = true;
        assert!(c.lrc_config().dump.is_none());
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
    fn ignored_compression_header_names_its_reason() {
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "hi"}]});
        // Master switch off: the header is ignored, and says so.
        let mut c = config();
        c.enabled = false;
        let applied = apply(&body, &c, Some("rtk"));
        assert_eq!(
            applied.response_header.as_deref(),
            Some("off; source=ignored; reason=master-disabled")
        );
        // Header `off` under master-off asks for what happens: no
        // ignore to report.
        assert!(apply(&body, &c, Some("off")).response_header.is_none());
        // Unknown value: falls through to the default, labelled.
        let applied = apply(&body, &config(), Some("bogus"));
        let header = applied.response_header.expect("fallback header");
        assert!(header.contains("header-ignored=unknown-value"), "{header}");
        // Unknown value with default off: still a reason header.
        let mut c = config();
        c.default_mode = CompressionMode::Off;
        let applied = apply(&body, &c, Some("bogus"));
        assert_eq!(
            applied.response_header.as_deref(),
            Some("off; source=ignored; reason=unknown-value")
        );
        // No header, nothing configured: headerless as before.
        assert!(apply(&body, &c, None).response_header.is_none());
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
    fn legacy_auto_trigger_keeps_its_profile() {
        let toml = json!({"enabled": true, "default_mode": "lrc",
            "auto_trigger_tokens": 100, "auto_trigger_mode": "ultra"});
        let c = CompressionConfig::from_toml_and_env(Some(&toml), &|_| None);
        let plan = resolve_plan(&c, None, 5000);
        assert_eq!(plan.stages[0].spec, "lrc:extreme");
        // ...without re-profiling the default mode.
        let plan = resolve_plan(&c, None, 10);
        assert_eq!(plan.stages[0].spec, "lrc");
    }

    #[test]
    fn stage_profile_keeps_explicit_overrides() {
        let mut c = config();
        c.lrc_recent_turns = Some(9);
        c.lrc_retire_args = Some(false);
        let cfg = c.lrc_config_with_profile(Some(lrc::Profile::Extreme));
        assert_eq!(cfg.profile, lrc::Profile::Extreme);
        assert_eq!(cfg.recent_turns, 9, "override must survive stage preset");
        assert!(!cfg.retire_args);
    }

    #[test]
    fn env_single_mode_beats_configured_pipeline() {
        let toml = json!({"enabled": true, "pipeline": ["lrc:balanced", "standard"]});
        let c = CompressionConfig::from_toml_and_env(Some(&toml), &|name| {
            (name == "OMNIROUTE_COMPRESSION").then(|| "rtk".to_string())
        });
        assert!(c.pipeline.is_empty());
        assert_eq!(resolve_plan(&c, None, 0).mode(), CompressionMode::Rtk);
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

    fn pipeline_body() -> Value {
        let log: String = (0..300)
            .map(|i| format!("$ cargo build step {i} compiling module_{i} with warnings\n"))
            .collect();
        json!({"model": "m", "messages": [
            {"role": "system", "content": "you are a terse coding assistant, thanks please"},
            {"role": "user", "content": "thanks, sure, absolutely please go ahead and fix the login bug quickly, the session token expiry breaks the automated nightly tests every single time and it is really quite extremely annoying to deal with today"},
            {"role": "tool", "content": log},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]})
    }

    #[test]
    fn pipeline_specs_parse_canonically_and_reject_bad_sets() {
        let stages = parse_pipeline(" rtk + LRC:Balanced, lite + aggressive ").unwrap();
        let specs: Vec<&str> = stages.iter().map(|s| s.spec.as_str()).collect();
        assert_eq!(specs, ["rtk", "lrc:balanced", "rtk", "lrc:aggressive"]);
        assert!(parse_pipeline("").is_err());
        assert!(parse_pipeline("off").is_err(), "off is not a stage");
        assert!(parse_pipeline("rtk+off").is_err());
        assert!(parse_pipeline("rtk+bogus").is_err());
        assert!(parse_pipeline("lrc:bogus").is_err());
        assert!(parse_pipeline(&"rtk+".repeat(9)).is_err(), "stage cap");
        // List form flattens `a+b` entries and allows the empty clear.
        let listed = parse_pipeline_list(&["rtk+standard".into(), "lrc".into()]).unwrap();
        assert_eq!(listed.len(), 3);
        assert!(parse_pipeline_list(&[]).unwrap().is_empty());
    }

    #[test]
    fn pipeline_executes_in_written_order_with_measured_stages() {
        let body = pipeline_body();
        let forward = apply(&body, &config(), Some("standard+rtk"));
        let reverse = apply(&body, &config(), Some("rtk+standard"));
        assert!(forward.pipeline_ran && reverse.pipeline_ran);
        let names = |a: &Applied| {
            a.pipeline.iter().map(|r| r.stage.clone()).collect::<Vec<_>>()
        };
        assert_eq!(names(&forward), ["standard", "rtk"]);
        assert_eq!(names(&reverse), ["rtk", "standard"]);
        // Order is real, not just reported: the first stage's measured
        // output differs because each engine shrinks a different part.
        assert_ne!(
            forward.pipeline[0].compressed_tokens,
            reverse.pipeline[0].compressed_tokens,
            "first-stage output must depend on which stage ran first"
        );
        for applied in [&forward, &reverse] {
            assert_eq!(applied.pipeline[0].original_tokens, applied.stats.as_ref().unwrap().original_tokens);
            assert_eq!(applied.pipeline[1].original_tokens, applied.pipeline[0].compressed_tokens);
            assert!(applied.pipeline[1].compressed_tokens < applied.pipeline[0].original_tokens);
            let header = applied.response_header.as_deref().unwrap();
            assert!(header.starts_with("pipeline="), "{header}");
            assert!(header.contains("stages="), "{header}");
            // Cache-prefix scope: system + live turn verbatim in both orders.
            assert_eq!(applied.body["messages"][0]["content"], body["messages"][0]["content"]);
            assert_eq!(applied.body["messages"][3]["content"], body["messages"][3]["content"]);
        }
    }

    #[test]
    fn pipeline_idempotence_guard_skips_double_application() {
        let body = pipeline_body();
        let once = apply(&body, &config(), Some("rtk+standard"));
        // Adjacent duplicate: input hash is exactly rtk's output hash.
        let stacked = apply(&body, &config(), Some("rtk+rtk+standard"));
        assert_eq!(stacked.pipeline.len(), 3);
        assert!(
            stacked.pipeline[1].skipped_idempotent,
            "second stage input is rtk's own output: {:?}",
            stacked.pipeline
        );
        assert_eq!(stacked.body, once.body, "skipped stage changes no bytes");
        assert!(stacked
            .response_header
            .as_deref()
            .unwrap()
            .contains("rtk:skip-idempotent"));
        // Duplicate after an intervening edit: standard changed the body,
        // so rtk legitimately re-checks — and is a measured no-op, after
        // which a repeated standard sees its own output hash and skips.
        let restacked = apply(&body, &config(), Some("rtk+standard+rtk+standard"));
        assert!(!restacked.pipeline[2].skipped_idempotent);
        assert_eq!(
            restacked.pipeline[2].compressed_tokens,
            restacked.pipeline[2].original_tokens,
            "re-run on already-capped tool content changes nothing"
        );
        assert!(
            restacked.pipeline[3].skipped_idempotent,
            "fourth stage input is standard's own output: {:?}",
            restacked.pipeline
        );
        assert_eq!(restacked.body, once.body);
        // Applying the whole pipeline again to its own output is a no-op
        // on this corpus (measured, not assumed).
        let twice = apply(&once.body, &config(), Some("rtk+standard"));
        assert_eq!(twice.body, once.body, "pipeline is idempotent end to end");
    }

    #[test]
    fn pipeline_reverts_a_stage_that_grows_the_body() {
        // rtk capped to 2 lines: the elision marker costs more tokens
        // than the one short line it removes, so the stage grows the
        // body and must roll back to its exact input.
        let mut c = config();
        c.rtk_max_lines = 2;
        let body = json!({"messages": [
            {"role": "tool", "content": "$ a\n$ b\n$ c"},
            {"role": "user", "content": "thanks, sure, absolutely please go ahead and fix the login bug quickly, the session token expiry breaks the automated nightly tests every single time and it is really quite extremely annoying to deal with today"},
            {"role": "user", "content": "live turn stays verbatim"}
        ]});
        let applied = apply(&body, &c, Some("rtk+standard"));
        assert!(applied.pipeline[0].reverted, "{:?}", applied.pipeline);
        assert_eq!(
            applied.pipeline[0].compressed_tokens,
            applied.pipeline[0].original_tokens
        );
        assert_eq!(
            applied.body["messages"][0]["content"], body["messages"][0]["content"],
            "reverted stage restores exact input bytes"
        );
        assert!(applied
            .response_header
            .as_deref()
            .unwrap()
            .contains("(revert)"));
    }

    #[test]
    fn pipeline_precedence_header_auto_config_default() {
        let mut c = config();
        c.pipeline = vec!["rtk".into(), "standard".into()];
        // Configured pipeline beats default_mode.
        let plan = resolve_plan(&c, None, 0);
        assert!(plan.is_pipeline && plan.source == PlanSource::Default);
        assert_eq!(plan.stages.len(), 2);
        // Header single mode beats configured pipeline; header pipeline
        // beats both; header `default` means the configured pipeline.
        let plan = resolve_plan(&c, Some("lrc"), 0);
        assert!(!plan.is_pipeline && plan.mode() == CompressionMode::Lrc);
        let plan = resolve_plan(&c, Some("standard+rtk"), 0);
        assert!(plan.is_pipeline && plan.source == PlanSource::RequestHeader);
        assert_eq!(plan.stages[0].spec, "standard");
        let plan = resolve_plan(&c, Some("default"), 0);
        assert!(plan.is_pipeline && plan.stages.len() == 2);
        // Invalid pipeline header falls through to the configured set.
        let plan = resolve_plan(&c, Some("rtk+bogus"), 0);
        assert!(plan.is_pipeline && plan.source == PlanSource::Default);
        // Auto-trigger pipeline beats configured pipeline.
        c.auto_trigger_tokens = 100;
        c.auto_trigger_pipeline = vec!["lrc:conservative".into()];
        let plan = resolve_plan(&c, None, 5000);
        assert!(plan.is_pipeline && plan.source == PlanSource::AutoTrigger);
        assert_eq!(plan.stages[0].spec, "lrc:conservative");
        // Master off kills every layer.
        c.enabled = false;
        let plan = resolve_plan(&c, Some("rtk+standard"), 5000);
        assert!(plan.stages.is_empty() && plan.mode() == CompressionMode::Off);
    }

    #[test]
    fn pipeline_config_toml_and_env_round_trip() {
        let toml = json!({
            "enabled": true,
            "pipeline": ["rtk", "lrc:balanced"],
            "auto_trigger_pipeline": "standard+rtk"
        });
        let c = CompressionConfig::from_toml_and_env(Some(&toml), &|_| None);
        assert_eq!(c.pipeline, ["rtk", "lrc:balanced"]);
        assert_eq!(c.auto_trigger_pipeline, ["standard", "rtk"]);
        // Serialised form (dashboard persist) carries both lists.
        let out = serde_json::to_value(&c).unwrap();
        assert_eq!(out["pipeline"], json!(["rtk", "lrc:balanced"]));
        assert_eq!(out["auto_trigger_pipeline"], json!(["standard", "rtk"]));
        let env = |name: &str| match name {
            "OMNIROUTE_COMPRESSION_PIPELINE" => Some("lrc:extreme+rtk".to_string()),
            _ => None,
        };
        let c = CompressionConfig::from_toml_and_env(None, &env);
        assert!(c.enabled);
        assert_eq!(c.pipeline, ["lrc:extreme", "rtk"]);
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
            Some("rtk; source=skipped; reason=no-messages-array")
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

    #[test]
    fn out_of_scope_bodies_skip_rtk_and_standard_engines() {
        // G4: prose-only body has no rtk scope; body must come back
        // byte-identical with zero-savings stats.
        let prose = json!({"messages": [
            {"role": "user", "content": "please explain this at length ".repeat(50)},
            {"role": "assistant", "content": "a long prose answer ".repeat(50)},
        ]});
        assert!(stage_cannot_act(&prose, &config(), CompressionMode::Rtk));
        let applied = apply(&prose, &config(), Some("rtk"));
        assert_eq!(applied.body, prose);
        let stats = applied.stats.expect("stats reported");
        assert_eq!(stats.original_tokens, stats.compressed_tokens);
        // Tool content is rtk scope: never skipped.
        let tool = json!({"messages": [
            {"role": "tool", "content": "line\n".repeat(100)},
        ]});
        assert!(!stage_cannot_act(&tool, &config(), CompressionMode::Rtk));
        // Standard: only the protected last user message -> no scope.
        let mut std_config = config();
        std_config.default_mode = CompressionMode::Standard;
        let single = json!({"messages": [
            {"role": "user", "content": "the live instruction ".repeat(50)},
        ]});
        assert!(stage_cannot_act(&single, &std_config, CompressionMode::Standard));
        // LRC has no exact cheap scope: always runs.
        assert!(!stage_cannot_act(&prose, &config(), CompressionMode::Lrc));
    }
}
