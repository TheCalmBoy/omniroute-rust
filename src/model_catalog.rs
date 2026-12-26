//! Built-in per-model capability catalog for models whose provider listing
//! carries no limits or modalities (the opencode / opencode-zen / opencode-go
//! families and relays re-exporting the same model ids).
//!
//! The reference gateway resolves these from a shared model-catalog snapshot;
//! this is the Rust equivalent. Rows originate from
//! <https://models.dev/api.json>, where capabilities are keyed by provider, but
//! resolution here is **model-first**: an exact `provider|model` row wins,
//! otherwise the same model id on any provider resolves, because relays and
//! gateways re-export the same ids and the capability belongs to the model.
//!
//! Row format: `provider|model|context|output|modalities|reasoning`
//! - `context` is the effective input limit (`min(limit.context, limit.input)`)
//! - `output` is the max output-token limit
//! - `modalities` is a `+`-joined subset of `text` / `image` / `pdf`
//! - `reasoning` is `R` when the model exposes selectable efforts

/// Upstream model-catalog endpoint (also the default `OMNIROUTE_MODEL_CATALOG_URL`).
pub const CATALOG_URL: &str = "https://models.dev/api.json";

/// `provider|model|context|output|modalities|reasoning` rows.
pub const CATALOG: &str = "
opencode-go|cat-jam-free|262144|131072|text|R
opencode-go|claude-haiku-5-5|1000000|128000|text+image+pdf|R
opencode-go|deepseek-v4-flash-vision-exp|1000000|384000|text+image|R
opencode-go|deepseek-v4-flash|1000000|384000|text|R
opencode-go|deepseek-v4-pro|1000000|384000|text|R
opencode-go|deepseek-v4.1-flash|1000000|384000|text+image|R
opencode-go|gemini-4-argon-contributor|1048576|65536|text+image+pdf|R
opencode-go|glm-5.2|1000000|131072|text|R
opencode-go|glm-5.3-flash|1000000|131072|text+image+pdf|R
opencode-go|glm-5.3|1000000|131072|text|R
opencode-go|gpt-5.6-luna|922000|128000|text+image+pdf|R
opencode-go|gpt-6-luna|922000|128000|text+image+pdf|R
opencode-go|grok-4.5|500000|500000|text+image|R
opencode-go|grok-4.6|500000|500000|text+image|R
opencode-go|grok-4.7|500000|500000|text+image+pdf|R
opencode-go|hy3|192000|128000|text|R
opencode-go|hy4-preview|1024000|64000|text|R
opencode-go|kimi-k2.6|262144|65536|text+image|R
opencode-go|kimi-k2.7-code|262144|262144|text+image|R
opencode-go|kimi-k3|1048576|131072|text+image|R
opencode-go|longcat-2.0|1000000|131072|text|R
opencode-go|longcat-2.5-preview-free|1000000|131072|text+image|R
opencode-go|mimo-v2.5-pro|1048576|128000|text|R
opencode-go|mimo-v2.5|1000000|128000|text+image|R
opencode-go|mimo-v2.6-flash|1048576|131072|text+image|R
opencode-go|mimo-v2.6-pro|1048576|131072|text+image|R
opencode-go|minimax-m2.7|204800|131072|text|R
opencode-go|minimax-m3.1-flash-free|1000000|512000|text+image+video|R
opencode-go|minimax-m3|1000000|131072|text+image|R
opencode-go|muse-spark-1.2-contributor|1048576|131072|text+image+pdf|R
opencode-go|muse-spark-1.3-contributor|1048576|131072|text+image+pdf|R
opencode-go|qwen3.6-plus|1000000|65536|text+image|R
opencode-go|qwen3.7-max|1000000|65536|text|R
opencode-go|qwen3.7-plus|1000000|65536|text+image|R
opencode-go|qwen3.8-flash|1000000|131072|text+image|R
opencode-go|qwen3.8-max|1000000|131072|text+image|R
opencode-go|space-bunny-free|524288|524288|text+image|R
opencode-go|space-bunny|524288|524288|text+image|R
opencode-go|step-5-preview-free|1000000|65536|text+image|R
opencode|big-pickle|160000|32000|text|R
opencode|cat-jam-free|262144|131072|text|R
opencode|claude-3-5-haiku|200000|8192|text+image+pdf|-
opencode|claude-fable-5-1|1000000|128000|text+image+pdf|R
opencode|claude-fable-5|1000000|128000|text+image+pdf|R
opencode|claude-haiku-4-5|200000|64000|text+image+pdf|R
opencode|claude-haiku-5-5|1000000|128000|text+image+pdf|R
opencode|claude-opus-4-1|200000|32000|text+image+pdf|R
opencode|claude-opus-4-5|200000|64000|text+image+pdf|R
opencode|claude-opus-4-6|1000000|128000|text+image+pdf|R
opencode|claude-opus-4-7|1000000|128000|text+image+pdf|R
opencode|claude-opus-4-8|1000000|128000|text+image+pdf|R
opencode|claude-opus-5-5|1000000|128000|text+image+pdf|R
opencode|claude-opus-5|1000000|128000|text+image+pdf|R
opencode|claude-sonnet-4-5|1000000|64000|text+image+pdf|R
opencode|claude-sonnet-4-6|1000000|64000|text+image+pdf|R
opencode|claude-sonnet-4|1000000|64000|text+image+pdf|R
opencode|claude-sonnet-5-5|1000000|128000|text+image+pdf|R
opencode|claude-sonnet-5|1000000|128000|text+image+pdf|R
opencode|deepseek-v4-flash-free|200000|128000|text|R
opencode|deepseek-v4-flash-vision-exp|1000000|384000|text+image|R
opencode|deepseek-v4-flash|1000000|384000|text|R
opencode|deepseek-v4-pro|1000000|384000|text|R
opencode|deepseek-v4.1-flash|1000000|384000|text+image|R
opencode|exo-free|1048576|131072|text+image|R
opencode|fledge-alpha-free|1048576|131072|text+image|R
opencode|gemini-3-flash|1048576|65536|text+image+pdf|R
opencode|gemini-3-pro|1048576|65536|text+image+pdf|R
opencode|gemini-3.1-pro|1048576|65536|text+image+pdf|R
opencode|gemini-3.5-flash-lite|1048576|65536|text+image+pdf|R
opencode|gemini-3.5-flash|1048576|65536|text+image+pdf|R
opencode|gemini-3.6-flash|1048576|65536|text+image+pdf|R
opencode|gemini-3.7-flash|1048576|65536|text+image+pdf|R
opencode|gemini-3.8-flash|1048576|65536|text+image+pdf|R
opencode|gemini-4-argon|1048576|65536|text+image+pdf|R
opencode|glm-4.6|204800|131072|text|R
opencode|glm-4.7-free|204800|131072|text|R
opencode|glm-4.7|204800|131072|text|R
opencode|glm-5-free|204800|131072|text|R
opencode|glm-5.1|204800|131072|text|R
opencode|glm-5.2|1000000|131072|text|R
opencode|glm-5.3-flash|1000000|131072|text+image+pdf|R
opencode|glm-5.3|1000000|131072|text|R
opencode|glm-5|204800|131072|text|R
opencode|gpt-5-codex|272000|128000|text+image|R
opencode|gpt-5-nano|272000|128000|text+image|R
opencode|gpt-5.1-codex-max|272000|128000|text+image|R
opencode|gpt-5.1-codex-mini|272000|128000|text+image|R
opencode|gpt-5.1-codex|272000|128000|text+image|R
opencode|gpt-5.1|272000|128000|text+image|R
opencode|gpt-5.2-codex|272000|128000|text+image+pdf|R
opencode|gpt-5.2|272000|128000|text+image|R
opencode|gpt-5.3-codex-spark|128000|128000|text|R
opencode|gpt-5.3-codex|272000|128000|text+image+pdf|R
opencode|gpt-5.4-mini|272000|128000|text+image+pdf|R
opencode|gpt-5.4-nano|272000|128000|text+image+pdf|R
opencode|gpt-5.4-pro|922000|128000|text+image+pdf|R
opencode|gpt-5.4|922000|128000|text+image+pdf|R
opencode|gpt-5.5-pro|922000|128000|text+image+pdf|R
opencode|gpt-5.5|922000|128000|text+image+pdf|R
opencode|gpt-5.6-luna|922000|128000|text+image+pdf|R
opencode|gpt-5.6-sol|922000|128000|text+image+pdf|R
opencode|gpt-5.6-terra|922000|128000|text+image+pdf|R
opencode|gpt-5|272000|128000|text+image|R
opencode|gpt-6-astra|922000|128000|text+image+pdf|R
opencode|gpt-6-luna|922000|128000|text+image+pdf|R
opencode|gpt-6-sol|922000|128000|text+image+pdf|R
opencode|gpt-6.1-sol|922000|128000|text+image+pdf|R
opencode|grok-4.5|500000|500000|text+image|R
opencode|grok-4.6|500000|500000|text+image|R
opencode|grok-4.7|500000|500000|text+image+pdf|R
opencode|grok-build-0.1|256000|256000|text+image+pdf|R
opencode|grok-code|256000|256000|text|R
opencode|hy3-free|190000|64000|text|R
opencode|hy3-preview-free|256000|64000|text|R
opencode|kimi-k2-thinking|262144|262144|text|R
opencode|kimi-k2.5-free|262144|262144|text+image|R
opencode|kimi-k2.5|262144|65536|text+image|R
opencode|kimi-k2.6|262144|65536|text+image|R
opencode|kimi-k2.7-code|262144|262144|text+image|R
opencode|kimi-k2|262144|262144|text|-
opencode|kimi-k3|1048576|131072|text+image|R
opencode|laguna-s-2.1-free|256000|32000|text|R
opencode|ling-2.6-flash-free|262100|32800|text|-
opencode|ling-3.0-flash-fin-free|262144|32768|text|R
opencode|ling-3.0-flash-free|262144|32768|text|R
opencode|ling-3.0-tiny-free|262144|32768|text|R
opencode|ling-3.1-flash-free|262144|32768|text|R
opencode|longcat-2.0-free|1000000|131072|text|R
opencode|longcat-2.5-preview-free|1000000|131072|text+image|R
opencode|mimo-v2-flash-free|262144|65536|text|R
opencode|mimo-v2-omni-free|262144|64000|text+image+pdf|R
opencode|mimo-v2-pro-free|1048576|64000|text|R
opencode|mimo-v2.5-free|200000|32000|text+image|R
opencode|mimo-v2.6-flash-free|200000|32000|text+image|R
opencode|minimax-m2.1-free|204800|131072|text|R
opencode|minimax-m2.1|204800|131072|text|R
opencode|minimax-m2.5-free|204800|131072|text|R
opencode|minimax-m2.5|204800|131072|text|R
opencode|minimax-m2.7|204800|131072|text|R
opencode|minimax-m3-free|200000|32000|text+image|R
opencode|minimax-m3.1-flash-free|1000000|512000|text+image+video|R
opencode|minimax-m3|512000|128000|text+image|R
opencode|mistral-large-4|524288|262144|text+image|R
opencode|muse-spark-1.2-contributor-free|1048576|131072|text+image+pdf|R
opencode|muse-spark-1.2|1048576|131072|text+image+pdf|R
opencode|muse-spark-1.3-contributor-free|1048576|131072|text+image+pdf|R
opencode|muse-spark-1.3|1048576|131072|text+image+pdf|R
opencode|nemotron-3-super-free|204800|128000|text|R
opencode|nemotron-3-ultra-free|1000000|128000|text|R
opencode|nemotron-3.5-lightning-free|262144|262144|text|R
opencode|north-mini-code-free|256000|64000|text|R
opencode|qwen3-coder|262144|65536|text|-
opencode|qwen3.5-plus|262144|65536|text+image|R
opencode|qwen3.6-plus-free|262144|65536|text+image|R
opencode|qwen3.6-plus|262144|65536|text+image|R
opencode|qwen3.8-flash|1000000|131072|text+image|R
opencode|qwen3.8-max|262144|131072|text+image|R
opencode|ring-2.6-1t-free|262000|66000|text|R
opencode|space-bunny-free|524288|524288|text+image|R
opencode|step-5-preview-free|1000000|65536|text+image|R
opencode|trinity-large-preview-free|131072|131072|text|-
opencode|x-preview-f-free|1000000|131072|text+image|R
";

/// models.dev list pricing for one model, USD per 1M tokens.
///
/// Each field is retained independently: a feed row that publishes only
/// `cost.input` keeps that figure instead of collapsing to "unknown", and a
/// missing field stays `None` rather than becoming a guessed zero. An
/// entirely empty `ModelCost` is never produced by the feed parser; it only
/// arises when migrating a pre-pricing disk cache whose row recorded the old
/// boolean `free: false` verdict without amounts, and means "known to
/// charge, amount unknown".
#[derive(Debug, Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ModelCost {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_per_1m: Option<f64>,
    /// models.dev `cost.context_over_200k`: the per-1M prices that apply
    /// once the prompt crosses 200k tokens (often 2x). Ignoring the tier
    /// under-billed long-context requests by that factor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_input_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_output_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_cache_read_per_1m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_cache_write_per_1m: Option<f64>,
}

impl ModelCost {
    /// Explicit zero pricing (a genuinely free model, or local inference).
    pub const FREE: Self = Self {
        input_per_1m: Some(0.0),
        output_per_1m: Some(0.0),
        cache_read_per_1m: None,
        cache_write_per_1m: None,
        tier_input_per_1m: None,
        tier_output_per_1m: None,
        tier_cache_read_per_1m: None,
        tier_cache_write_per_1m: None,
    };

    pub fn priced(input_per_1m: f64, output_per_1m: f64, cache_read_per_1m: Option<f64>) -> Self {
        Self {
            input_per_1m: Some(input_per_1m),
            output_per_1m: Some(output_per_1m),
            cache_read_per_1m,
            cache_write_per_1m: None,
            tier_input_per_1m: None,
            tier_output_per_1m: None,
            tier_cache_read_per_1m: None,
            tier_cache_write_per_1m: None,
        }
    }

    /// The old boolean verdict, derived from the retained pricing:
    /// `Some(true)` only when input and output are both published as zero,
    /// `Some(false)` when any published price charges (or the empty
    /// known-paid migration sentinel above), `None` when the published
    /// fields cannot settle it (e.g. input zero, output unpublished).
    pub fn free_verdict(&self) -> Option<bool> {
        // Tier prices count: base $0 with a paid context_over_200k
        // tier bills long-context requests, so it is not free.
        let prices = [
            self.input_per_1m,
            self.output_per_1m,
            self.cache_read_per_1m,
            self.cache_write_per_1m,
            self.tier_input_per_1m,
            self.tier_output_per_1m,
            self.tier_cache_read_per_1m,
            self.tier_cache_write_per_1m,
        ];
        if prices.iter().flatten().any(|price| *price > 0.0) {
            return Some(false);
        }
        match (self.input_per_1m, self.output_per_1m) {
            (Some(input), Some(output)) => Some(input == 0.0 && output == 0.0),
            // No amounts at all: the legacy known-paid sentinel.
            _ if prices.iter().all(Option::is_none) => Some(false),
            _ => None,
        }
    }

    /// Blended USD per 1M tokens for cost comparisons: 75% input / 25%
    /// output (agentic traffic is input-heavy), with the input leg
    /// cache-aware — when a cache-read price is published, half the input
    /// is assumed served from cache at that price (capped at the fresh
    /// input price, so a cache premium never penalises a model). `None`
    /// when input or output pricing is unpublished: an unknown price must
    /// score neutral, never as zero.
    /// USD cost of one response's usage at list pricing. `None` when a
    /// leg that actually consumed tokens has no published price — an
    /// unknown price must never read as free. Cache reads/writes fall
    /// back to the fresh-input price when no cache price is published.
    pub fn cost_usd(
        &self,
        prompt_tokens: u64,
        completion_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
    ) -> Option<f64> {
        let per_token = |price: Option<f64>, tokens: u64| -> Option<f64> {
            if tokens == 0 {
                return Some(0.0);
            }
            price
                .filter(|p| p.is_finite() && *p >= 0.0)
                .map(|p| p * tokens as f64 / 1_000_000.0)
        };
        let fresh_input = prompt_tokens.saturating_sub(cache_read_tokens);
        // Long-context tier: past 200k prompt tokens the tier prices
        // replace the base ones leg by leg where published.
        let tier = prompt_tokens > 200_000;
        let pick = |base: Option<f64>, tier_price: Option<f64>| {
            if tier {
                tier_price.or(base)
            } else {
                base
            }
        };
        let input = pick(self.input_per_1m, self.tier_input_per_1m);
        Some(
            per_token(input, fresh_input)?
                + per_token(
                    pick(self.cache_read_per_1m, self.tier_cache_read_per_1m).or(input),
                    cache_read_tokens,
                )?
                + per_token(
                    pick(self.cache_write_per_1m, self.tier_cache_write_per_1m).or(input),
                    cache_write_tokens,
                )?
                + per_token(
                    pick(self.output_per_1m, self.tier_output_per_1m),
                    completion_tokens,
                )?,
        )
    }

    pub fn blended_per_1m(&self) -> Option<f64> {
        let input = self.input_per_1m?;
        let output = self.output_per_1m?;
        if !input.is_finite() || !output.is_finite() || input < 0.0 || output < 0.0 {
            return None;
        }
        let effective_input = match self.cache_read_per_1m {
            Some(cache_read) if cache_read.is_finite() && cache_read >= 0.0 => {
                0.5 * input + 0.5 * cache_read.min(input)
            }
            _ => input,
        };
        Some(0.75 * effective_input + 0.25 * output)
    }
}

/// One resolved catalog row.
#[derive(Debug, Clone, PartialEq)]
pub struct CatalogEntry {
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub modalities: Vec<String>,
    pub reasoning: bool,
    /// False when the feed said nothing about reasoning: `reasoning`
    /// is then a placeholder, not a catalog fact.
    pub reasoning_known: bool,
    /// models.dev `modalities.output`; empty = the catalog does not
    /// speak for this id (built-in snapshot rows carry none).
    pub output_modalities: Vec<String>,
    /// models.dev `tool_call`; `None` = unknown, never guessed.
    pub tool_call: Option<bool>,
    /// models.dev `structured_output`; `None` = unknown.
    pub structured_output: Option<bool>,
    /// Retained models.dev pricing; `None` when the metadata does not speak
    /// for this id (built-in snapshot rows, or an id models.dev does not
    /// list). Drives the OpenCode free lane (via [`CatalogEntry::free`])
    /// and the decision router's cost term.
    pub cost: Option<ModelCost>,
    /// models.dev `deprecated` marker (also set for a retired/disabled status
    /// or a published retirement date).
    pub deprecated: bool,
}

impl CatalogEntry {
    /// Derived free verdict; see [`ModelCost::free_verdict`].
    pub fn free(&self) -> Option<bool> {
        self.cost.and_then(|cost| cost.free_verdict())
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub provider: String,
    pub model: String,
    pub context_window: i64,
    pub max_output_tokens: i64,
    pub modalities: Vec<String>,
    pub reasoning: bool,
    /// Default true: caches written before this field recorded the
    /// feed's bool as-is. New ingests set it from field presence.
    #[serde(default = "default_true")]
    pub reasoning_known: bool,
    /// Defaulted so caches written before output/tool fields still load.
    #[serde(default)]
    pub output_modalities: Vec<String>,
    #[serde(default)]
    pub tool_call: Option<bool>,
    #[serde(default)]
    pub structured_output: Option<bool>,
    /// Defaulted so caches written before pricing retention still load.
    #[serde(default)]
    pub cost: Option<ModelCost>,
    /// Pre-pricing caches stored only the boolean verdict. Read once at
    /// load and migrated into `cost` by [`Index::from_rows`]; never
    /// written back.
    #[serde(default, skip_serializing, rename = "free")]
    pub legacy_free: Option<bool>,
    #[serde(default)]
    pub deprecated: bool,
}

impl Row {
    /// Pricing with the legacy boolean verdict migrated in: `free: true`
    /// is exactly zero pricing, `free: false` is the empty known-paid
    /// sentinel (see [`ModelCost`]).
    fn resolved_cost(&self) -> Option<ModelCost> {
        self.cost.or(match self.legacy_free {
            Some(true) => Some(ModelCost::FREE),
            Some(false) => Some(ModelCost::default()),
            None => None,
        })
    }
}

/// Model-keyed capability index.
#[derive(Debug, Default)]
pub struct Index {
    by_model: std::collections::BTreeMap<String, Vec<Row>>,
}

impl Index {
    fn from_rows(rows: Vec<Row>) -> Self {
        let mut by_model: std::collections::BTreeMap<String, Vec<Row>> =
            std::collections::BTreeMap::new();
        for mut row in rows {
            // Migrate the legacy boolean verdict into retained pricing once,
            // so a re-saved cache keeps the verdict in its new form.
            row.cost = row.resolved_cost();
            row.legacy_free = None;
            by_model
                .entry(row.model.to_ascii_lowercase())
                .or_default()
                .push(row);
        }
        Self { by_model }
    }

    /// Number of distinct model ids in the index.
    pub fn model_count(&self) -> usize {
        self.by_model.len()
    }

    pub fn row_count(&self) -> usize {
        self.by_model.values().map(|rows| rows.len()).sum()
    }

    pub fn priced_row_count(&self) -> usize {
        self.by_model
            .values()
            .flat_map(|rows| rows.iter())
            .filter(|row| row.cost.is_some())
            .count()
    }

    /// Model-first lookup: an exact `provider|model` row wins, otherwise the same
    /// model id on any provider resolves (relays and gateways re-export ids).
    /// Disagreeing rows take the most common value, ties resolved conservatively
    /// (smaller window / fewer modalities) so a relay is never over-advertised.
    pub fn lookup(&self, provider: &str, model: &str) -> Option<CatalogEntry> {
        // Normalised candidates, exact first: full id, bare segment,
        // then effort-suffixed variants (`-high`, `:xhigh`, `(max)`)
        // stripped — only as a fallback, so a real `qwen-max` row wins.
        let lower = model.trim().to_ascii_lowercase();
        let bare = lower.rsplit('/').next().unwrap_or(&lower).to_string();
        let mut candidates = vec![lower.clone(), bare.clone()];
        for base in [lower.clone(), bare] {
            for suffix in [
                "-minimal",
                "-low",
                "-medium",
                "-high",
                "-xhigh",
                "-max",
                "-none",
                ":minimal",
                ":low",
                ":medium",
                ":high",
                ":xhigh",
                ":max",
                ":none",
                "(minimal)",
                "(low)",
                "(medium)",
                "(high)",
                "(xhigh)",
                "(max)",
            ] {
                if let Some(stripped) = base.strip_suffix(suffix) {
                    candidates.push(stripped.to_string());
                    candidates.push(stripped.rsplit('/').next().unwrap_or(stripped).to_string());
                }
            }
        }
        candidates.dedup();
        for candidate in &candidates {
            if let Some(entry) = self.lookup_key(provider, candidate) {
                return Some(entry);
            }
        }
        None
    }

    /// Median blended price among priced rows for this model id, for
    /// cost *ordering* only (a compatible relay whose own price is
    /// unknown). Never used for billing/spend: another provider's
    /// price is an ordering estimate, not this provider's price.
    pub fn ordering_blended_estimate(&self, provider: &str, model: &str) -> Option<f64> {
        if let Some(cost) = self.lookup(provider, model).and_then(|e| e.cost) {
            if let Some(blended) = cost.blended_per_1m() {
                return Some(blended);
            }
        }
        let lower = model.trim().to_ascii_lowercase();
        let bare = lower.rsplit('/').next().unwrap_or(&lower).to_string();
        for candidate in [lower, bare] {
            let Some(rows) = self.by_model.get(&candidate) else {
                continue;
            };
            let mut prices: Vec<f64> = rows
                .iter()
                .filter_map(|row| row.resolved_cost())
                .filter_map(|cost| cost.blended_per_1m())
                .filter(|price| price.is_finite() && *price >= 0.0)
                .collect();
            if prices.is_empty() {
                continue;
            }
            prices.sort_by(|a, b| a.total_cmp(b));
            let mid = prices.len() / 2;
            return Some(if prices.len() % 2 == 1 {
                prices[mid]
            } else {
                (prices[mid - 1] + prices[mid]) / 2.0
            });
        }
        None
    }

    fn lookup_key(&self, provider: &str, model: &str) -> Option<CatalogEntry> {
        let rows = self.by_model.get(model)?;

        if let Some(row) = rows
            .iter()
            .find(|row| row.provider.eq_ignore_ascii_case(provider))
        {
            return Some(row.clone().into());
        }
        if rows.len() == 1 {
            return Some(rows[0].clone().into());
        }

        let pick = |values: Vec<i64>| -> i64 {
            let mut counts: std::collections::BTreeMap<i64, usize> =
                std::collections::BTreeMap::new();
            for v in values {
                *counts.entry(v).or_default() += 1;
            }
            counts
                .into_iter()
                .max_by_key(|(v, n)| (*n, std::cmp::Reverse(*v)))
                .map(|(v, _)| v)
                .unwrap_or_default()
        };
        let mut modality_counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for row in rows {
            *modality_counts.entry(row.modalities.join("+")).or_default() += 1;
        }
        let modalities = modality_counts
            .into_iter()
            .max_by_key(|(key, n)| (*n, std::cmp::Reverse(key.matches('+').count())))
            .map(|(key, _)| key)
            .unwrap_or_default();
        // Only rows that speak vote; silence is unknown, not "no".
        let spoken: Vec<bool> = rows
            .iter()
            .filter(|row| row.reasoning_known)
            .map(|row| row.reasoning)
            .collect();
        let reasoning_known = !spoken.is_empty();
        let reasoning = reasoning_known
            && spoken.iter().filter(|v| **v).count() * 2 >= spoken.len();
        // Output modalities: most common spoken set, ties to the
        // smaller set (never over-advertise a relay). Rows that do not
        // speak (built-in snapshot) do not vote for "creates nothing".
        let mut output_counts: std::collections::BTreeMap<String, usize> =
            std::collections::BTreeMap::new();
        for row in rows.iter().filter(|row| !row.output_modalities.is_empty()) {
            *output_counts
                .entry(row.output_modalities.join("+"))
                .or_default() += 1;
        }
        let output_modalities = output_counts
            .into_iter()
            .max_by_key(|(key, n)| (*n, std::cmp::Reverse(key.matches('+').count())))
            .map(|(key, _)| {
                key.split('+')
                    .filter(|m| !m.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        // Tri-state flags: majority of the rows that speak; a tie (or
        // silence) stays unknown rather than guessing.
        let majority = |spoken: Vec<bool>| -> Option<bool> {
            let yes = spoken.iter().filter(|v| **v).count();
            let no = spoken.len() - yes;
            match yes.cmp(&no) {
                std::cmp::Ordering::Greater => Some(true),
                std::cmp::Ordering::Less => Some(false),
                std::cmp::Ordering::Equal => None,
            }
        };

        Some(CatalogEntry {
            context_window: pick(rows.iter().map(|row| row.context_window).collect()),
            max_output_tokens: pick(rows.iter().map(|row| row.max_output_tokens).collect()),
            modalities: modalities
                .split('+')
                .filter(|m| !m.is_empty())
                .map(str::to_string)
                .collect(),
            reasoning,
            reasoning_known,
            output_modalities,
            tool_call: majority(rows.iter().filter_map(|row| row.tool_call).collect()),
            structured_output: majority(
                rows.iter()
                    .filter_map(|row| row.structured_output)
                    .collect(),
            ),
            cost: fallback_cost(rows),
            deprecated: rows.iter().all(|row| row.deprecated),
        })
    }

    /// Parse a `models.dev/api.json` payload, keeping models that publish a
    /// usable input limit. Returns the index and the number of rows parsed.
    pub fn from_models_dev(payload: &str) -> Result<(Self, usize), String> {
        let root: serde_json::Value = serde_json::from_str(payload).map_err(|e| e.to_string())?;
        let providers = root
            .as_object()
            .ok_or_else(|| "payload root is not an object".to_string())?;
        let mut rows = Vec::new();
        for (provider, entry) in providers {
            let Some(models) = entry.get("models").and_then(|models| models.as_object()) else {
                continue;
            };
            for (id, model) in models {
                let limit = model.get("limit");
                let context = limit
                    .and_then(|limit| limit.get("context"))
                    .and_then(|value| value.as_i64())
                    .unwrap_or(0);
                let input = limit
                    .and_then(|limit| limit.get("input"))
                    .and_then(|value| value.as_i64())
                    .unwrap_or(context);
                let output = limit
                    .and_then(|limit| limit.get("output"))
                    .and_then(|value| value.as_i64())
                    .unwrap_or(0);
                // The effective input window is the stricter of the two.
                let context_window = match (context > 0, input > 0) {
                    (true, true) => context.min(input),
                    (true, false) => context,
                    (false, true) => input,
                    (false, false) => 0,
                };
                if context_window <= 0 {
                    continue;
                }
                let modalities: Vec<String> = model
                    .pointer("/modalities/input")
                    .and_then(|modalities| modalities.as_array())
                    .map(|modalities| {
                        modalities
                            .iter()
                            .filter_map(|modality| modality.as_str())
                            .filter(|modality| {
                                matches!(
                                    *modality,
                                    "text" | "image" | "pdf" | "audio" | "video"
                                )
                            })
                            .map(str::to_string)
                            .collect()
                    })
                    // Missing modalities = unknown (empty), never an
                    // invented ["text"] presented as catalog fact.
                    .unwrap_or_default();
                let output_modalities: Vec<String> = model
                    .pointer("/modalities/output")
                    .and_then(|modalities| modalities.as_array())
                    .map(|modalities| {
                        modalities
                            .iter()
                            .filter_map(|modality| modality.as_str())
                            .filter(|modality| {
                                matches!(
                                    *modality,
                                    "text"
                                        | "image"
                                        | "audio"
                                        | "video"
                                        | "pdf"
                                        | "music"
                                        | "embedding"
                                        | "rerank"
                                        | "search"
                                )
                            })
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                rows.push(Row {
                    provider: provider.clone(),
                    model: id.clone(),
                    context_window,
                    max_output_tokens: output.max(0),
                    modalities,
                    reasoning: model
                        .get("reasoning")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false),
                    reasoning_known: model
                        .get("reasoning")
                        .and_then(|value| value.as_bool())
                        .is_some(),
                    output_modalities,
                    tool_call: model.get("tool_call").and_then(|value| value.as_bool()),
                    structured_output: model
                        .get("structured_output")
                        .and_then(|value| value.as_bool()),
                    cost: parse_cost(model),
                    legacy_free: None,
                    deprecated: metadata_deprecated(model),
                });
            }
        }
        let parsed = rows.len();
        Ok((Self::from_rows(rows), parsed))
    }
}

/// Retain the models.dev `cost` object (USD per 1M tokens): `input`,
/// `output`, `cache_read`, `cache_write`, each kept independently. A field
/// that is missing, non-numeric, negative, or non-finite stays unpublished
/// (`None`); a cost object with no usable field at all is `None`, so an
/// unknown price is never mistaken for free.
fn parse_cost(model: &serde_json::Value) -> Option<ModelCost> {
    let cost = model.get("cost")?;
    let price = |field: &str| {
        cost.get(field)
            .and_then(|value| value.as_f64())
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let tier = cost.get("context_over_200k");
    let tier_price = |field: &str| {
        tier.and_then(|tier| tier.get(field))
            .and_then(|value| value.as_f64())
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    let parsed = ModelCost {
        input_per_1m: price("input"),
        output_per_1m: price("output"),
        cache_read_per_1m: price("cache_read"),
        cache_write_per_1m: price("cache_write"),
        tier_input_per_1m: tier_price("input"),
        tier_output_per_1m: tier_price("output"),
        tier_cache_read_per_1m: tier_price("cache_read"),
        tier_cache_write_per_1m: tier_price("cache_write"),
    };
    (parsed != ModelCost::default()).then_some(parsed)
}

/// Pricing for the model-first fallback (same id, no exact provider row).
///
/// Only a unanimous free verdict survives: a model free on one relay and
/// charged on another must never resolve as free, so when any row charges,
/// the representative price is drawn from the charging rows only. Among
/// the eligible rows the median blended price wins (one coherent row's
/// figures, not per-field medians), so a single relay's markup or discount
/// does not set the price. Rows with no blended figure (partial or legacy
/// known-paid) sort last; if none has one, the first eligible row stands.
fn fallback_cost(rows: &[Row]) -> Option<ModelCost> {
    // No invented price: another provider's median is not this provider's
    // price. Only a unanimous verdict survives the model-first fallback —
    // every spoken row agrees on the exact figures (incl. unanimous free).
    let spoken: Vec<ModelCost> = rows.iter().filter_map(|row| row.cost).collect();
    let first = *spoken.first()?;
    spoken.iter().all(|cost| *cost == first).then_some(first)
}

fn default_true() -> bool {
    true
}

fn is_iso_date(s: &str) -> bool {
    s.len() == 10
        && s.as_bytes().get(4) == Some(&b'-')
        && s.as_bytes().get(7) == Some(&b'-')
        && s.chars().all(|c| c.is_ascii_digit() || c == '-')
}

/// Today as `YYYY-MM-DD` (UTC), for retirement-date comparison.
fn today_utc_iso() -> String {
    let days = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        / 86_400) as i64;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// models.dev deprecation markers: the boolean flag, a retired/disabled
/// lifecycle status, or a published retirement date.
fn metadata_deprecated(model: &serde_json::Value) -> bool {
    if model.get("deprecated").and_then(|value| value.as_bool()) == Some(true) {
        return true;
    }
    let status = model
        .get("status")
        .or_else(|| model.get("lifecycle"))
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(status.as_str(), "deprecated" | "retired" | "disabled") {
        return true;
    }
    // A future retirement date is not deprecated yet; only a date
    // that has arrived (or an unparseable non-null marker, kept
    // fail-visible) counts.
    ["deprecated_at", "retirement_date"].iter().any(|field| {
        match model.get(field) {
            None | Some(serde_json::Value::Null) => false,
            Some(value) => match value.as_str() {
                Some(date) if is_iso_date(date) => date <= today_utc_iso().as_str(),
                _ => true,
            },
        }
    })
}

impl From<Row> for CatalogEntry {
    fn from(row: Row) -> Self {
        let cost = row.resolved_cost();
        Self {
            context_window: row.context_window,
            max_output_tokens: row.max_output_tokens,
            modalities: row.modalities,
            reasoning: row.reasoning,
            reasoning_known: row.reasoning_known,
            output_modalities: row.output_modalities,
            tool_call: row.tool_call,
            structured_output: row.structured_output,
            cost,
            deprecated: row.deprecated,
        }
    }
}

/// The built-in snapshot, used until the first network refresh succeeds so the
/// gateway is never without capability data (offline / air-gapped deploys).
pub fn builtin_index() -> Index {
    Index::from_rows(
        CATALOG
            .lines()
            .filter_map(|line| {
                let mut parts = line.split('|');
                let provider = parts.next()?.to_string();
                let model = parts.next()?.to_string();
                let cost = if crate::router::combo::is_free_name(&model) {
                    Some(ModelCost::FREE)
                } else {
                    None
                };
                Some(Row {
                    provider,
                    model,
                    context_window: parts.next()?.parse().ok()?,
                    max_output_tokens: parts.next()?.parse().ok()?,
                    modalities: parts
                        .next()?
                        .split('+')
                        .filter(|modality| !modality.is_empty())
                        .map(str::to_string)
                        .collect(),
                    reasoning: parts.next()? == "R",
                    // The snapshot's R/- column is a recorded verdict.
                    reasoning_known: true,
                    // Nor output modalities / tool flags: unknown until
                    // the first models.dev refresh (or discovery/override).
                    output_modalities: Vec::new(),
                    tool_call: None,
                    structured_output: None,
                    cost,
                    legacy_free: None,
                    deprecated: false,
                })
            })
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct CacheFile {
    fetched_at_ms: u128,
    rows: Vec<Row>,
}

/// Disk cache location inside the data dir.
pub fn cache_path(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("model-catalog.json")
}

/// Load the on-disk cache. Returns the index and its fetch timestamp.
pub fn load_disk(path: &std::path::Path) -> Option<(Index, u128)> {
    let text = match crate::read_regular_file_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "model catalog cache unreadable");
            return None;
        }
    };
    let cache: CacheFile = match serde_json::from_str(&text) {
        Ok(cache) => cache,
        Err(e) => {
            crate::quarantine_corrupt_state(path, &e.to_string());
            return None;
        }
    };
    Some((Index::from_rows(cache.rows), cache.fetched_at_ms))
}

/// Persist the index atomically (temp file + rename).
pub fn save_disk(path: &std::path::Path, index: &Index) -> std::io::Result<()> {
    let rows: Vec<Row> = index
        .by_model
        .values()
        .flat_map(|rows| rows.iter().cloned())
        .collect();
    let cache = CacheFile {
        fetched_at_ms: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0),
        rows,
    };
    crate::write_atomic_private(path, &serde_json::to_vec(&cache)?)
}

fn is_stale(fetched_at_ms: u128, ttl_hours: u64) -> bool {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    now.saturating_sub(fetched_at_ms) > u128::from(ttl_hours) * 3_600_000
}

/// Install the process-wide index used by `lookup`.
static INDEX: std::sync::OnceLock<std::sync::RwLock<std::sync::Arc<Index>>> =
    std::sync::OnceLock::new();

fn shared() -> &'static std::sync::RwLock<std::sync::Arc<Index>> {
    INDEX.get_or_init(|| std::sync::RwLock::new(std::sync::Arc::new(builtin_index())))
}

pub fn install(index: Index) {
    *shared()
        .write()
        .unwrap_or_else(|poison| poison.into_inner()) = std::sync::Arc::new(index);
}

/// Model ids currently resolvable (built-in snapshot until a refresh lands).
pub fn model_count() -> usize {
    shared()
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .model_count()
}

/// Load the disk cache when present, else the built-in snapshot.
/// Returns `(model_count, from_disk)`.
pub fn bootstrap(data_dir: &std::path::Path) -> (usize, bool) {
    if let Some((index, fetched_at)) = load_disk(&cache_path(data_dir)) {
        // A wiped/tiny cache (a bad refresh persisted before the sanity
        // gate existed) must not replace the built-in snapshot, and a
        // future-dated cache must not pin itself as forever-fresh.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        let sane =
            index.row_count() >= builtin_index().row_count() / 2 && fetched_at <= now + 86_400_000;
        if sane {
            install(index);
            return (model_count(), true);
        }
        tracing::warn!(
            rows = index.row_count(),
            "model catalog disk cache failed sanity check; using built-in snapshot"
        );
    }
    install(builtin_index());
    (model_count(), false)
}

/// Fetch the upstream catalog, persist it, and install it.
pub async fn refresh(
    client: &reqwest::Client,
    url: &str,
    data_dir: &std::path::Path,
) -> anyhow::Result<(usize, u128)> {
    let response = client
        .get(url)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    if !response.status().is_success() {
        anyhow::bail!("model catalog answered HTTP {}", response.status());
    }
    let payload = crate::upstream::executor::read_response_text_capped(
        response,
        crate::upstream::executor::MAX_CATALOG_BODY_BYTES,
    )
    .await?;
    let (index, rows) = Index::from_models_dev(&payload).map_err(anyhow::Error::msg)?;
    // Keep-last-good: an empty/truncated feed (`{}` parses fine) must not
    // wipe pricing and capabilities. Validate before swap or persist.
    let current = shared()
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    let min_rows = (current.row_count() / 2).max(50);
    if rows < min_rows {
        anyhow::bail!(
            "model catalog refresh rejected: {rows} rows is below the sanity floor {min_rows} (keeping last good catalog)"
        );
    }
    let current_priced = current.priced_row_count();
    if current_priced > 0 && index.priced_row_count() < current_priced / 2 {
        anyhow::bail!(
            "model catalog refresh rejected: priced rows collapsed {} -> {} (keeping last good catalog)",
            current_priced,
            index.priced_row_count()
        );
    }
    save_disk(&cache_path(data_dir), &index)?;
    let fetched_at = load_disk(&cache_path(data_dir))
        .map(|(_, at)| at)
        .unwrap_or(0);
    install(index);
    Ok((rows, fetched_at))
}

/// Client for a catalog URL: public URLs get the public-only redirect
/// policy; an explicitly configured local mirror keeps default redirects,
/// since the operator chose that target deliberately.
pub fn client_for(url: &str) -> reqwest::Client {
    let public = crate::server::providers_admin::validate_base_url(
        url,
        crate::server::providers_admin::SsrfPolicy::PublicOnly,
    )
    .is_ok();
    if public {
        reqwest::Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
            .redirect(crate::server::providers_admin::public_redirect_policy())
            .build()
            .unwrap_or_else(|_| crate::upstream::executor::explicit_egress_client())
    } else {
        // Local mirror: default redirects, but still no inherited
        // environment proxy (see explicit_egress_client).
        reqwest::Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .build()
            .unwrap_or_else(|_| crate::upstream::executor::explicit_egress_client())
    }
}

/// Background refresher: refreshes when the cached snapshot is stale, then
/// re-checks hourly. Failures are logged and retried on the next tick; the
/// previous index stays in place.
pub fn spawn_background(data_dir: std::path::PathBuf, ttl_hours: u64, url: String) {
    // A public catalog URL gets the public-only redirect policy; an
    // explicitly configured local mirror keeps default redirects, since the
    // operator chose that target deliberately.
    let client = client_for(&url);
    tokio::spawn(async move {
        let mut first = true;
        loop {
            let stale = load_disk(&cache_path(&data_dir))
                .map(|(_, fetched_at)| is_stale(fetched_at, ttl_hours))
                .unwrap_or(true);
            if first || stale {
                match refresh(&client, &url, &data_dir).await {
                    Ok((rows, _)) => {
                        tracing::info!(
                            "model catalog refreshed: {rows} rows from {}",
                            crate::redact_url_for_log(&url)
                        );
                        first = false;
                    }
                    Err(error) => {
                        tracing::warn!(
                            "model catalog refresh failed ({}): {error}",
                            crate::redact_url_for_log(&url)
                        );
                        // Retry sooner after a failure, but never hot-loop.
                        if !first {
                            tokio::time::sleep(std::time::Duration::from_secs(300)).await;
                        }
                        first = false;
                    }
                }
            }
            crate::sleep_wall(std::time::Duration::from_secs(3600)).await;
        }
    });
}

/// Look up one provider/model pair in the active index.
pub fn lookup(provider: &str, model: &str) -> Option<CatalogEntry> {
    let entry = shared()
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .lookup(provider, model);
    entry.map(|mut entry| {
        apply_overrides(provider, model, &mut entry);
        entry
    })
}

pub fn ordering_blended_estimate(provider: &str, model: &str) -> Option<f64> {
    shared()
        .read()
        .unwrap_or_else(|poison| poison.into_inner())
        .ordering_blended_estimate(provider, model)
}

/// Feed entries this gateway has measured to be wrong.
///
/// models.dev publishes a uniform `200000 / 32000` for the OpenCode **free**
/// ids, and every one probed so far rejects that as an understatement: a
/// ~1 050 060-token prompt is accepted by `deepseek-v4.1-flash-free` and
/// `glm-5.3-flash-free`, `mimo-v2.6-flash-free` answers with an explicit
/// "maximum context length is 1048576", and `nemotron-3.5-lightning-free` with
/// "… is 1000000". Bracket-probing the two free ids puts their real ceiling at
/// 1 048 576 (glm states it outright; deepseek accepts ~1.02M and rejects
/// ~1.11M), so the declared value below is the Go sibling's 1 000 000 — equal
/// to it, and provably under the measured ceiling. The free entries also share one output figure, which is how
/// a placeholder looks, so they are aligned with their paid sibling on the Go
/// tier — the same weights, served on the anonymous lane. The lane also accepts
/// the sibling's output cap (`max_tokens: 384000` / `131072` on a tiny prompt
/// returns 200 rather than a validation error), which is what makes the output
/// figures safe to declare; a full-length generation test was not run.
///
/// Format: `(model id, context_window, max_output_tokens)`. Re-verify with a
/// direct probe (`/zen/v1/chat/completions`, `Bearer public`) before editing:
/// each entry must stay at or under what the upstream demonstrably accepts.
const LIMIT_OVERRIDES: &[(&str, i64, i64)] = &[
    ("deepseek-v4.1-flash-free", 1_000_000, 384_000),
    ("glm-5.3-flash-free", 1_000_000, 131_072),
    ("mimo-v2.6-flash-free", 1_048_576, 131_072),
    ("nemotron-3.5-lightning-free", 1_000_000, 262_144),
];

/// Feed **modality** entries this gateway has measured to be wrong.
///
/// models.dev has the PDF capability of the two GLM/DeepSeek free ids exactly
/// backwards. Direct probe (2026-10-17, `file` content part carrying a one-page
/// PDF whose text is "HELLO PDF", full lane shape):
///
/// * `deepseek-v4.1-flash-free` answered `HELLO` / `HELLO PDF` — it reads the
///   attachment — while the feed lists only `text` + `image`;
/// * `glm-5.3-flash-free` answered `400 … content part type "file" is not
///   supported` three times out of three, while the feed advertises `pdf`.
///
/// This is not cosmetic: `chat_core` filters candidates on `supports_pdf` when
/// the request carries a file part, so the old values excluded the model that
/// works and selected the one that 400s.
const MODALITY_OVERRIDES: &[(&str, &[&str])] = &[
    ("deepseek-v4.1-flash-free", &["text", "image", "pdf"]),
    ("glm-5.3-flash-free", &["text", "image"]),
];

fn apply_overrides(provider: &str, model: &str, entry: &mut CatalogEntry) {
    // Measured on the OpenCode lane only; the same id on another
    // provider keeps that provider's published figures.
    if !provider.to_ascii_lowercase().starts_with("opencode") {
        return;
    }
    let bare = model.rsplit('/').next().unwrap_or(model);
    if let Some((_, modalities)) = MODALITY_OVERRIDES.iter().find(|(id, _)| *id == bare) {
        entry.modalities = modalities.iter().map(|m| (*m).to_string()).collect();
    }
    apply_limit_override(bare, entry);
}

fn apply_limit_override(model: &str, entry: &mut CatalogEntry) {
    let bare = model.rsplit('/').next().unwrap_or(model);
    let Some((_, context, output)) = LIMIT_OVERRIDES.iter().find(|(id, _, _)| *id == bare) else {
        return;
    };
    // Exact measured values, not raise-only: a feed that overstates
    // the window is as wrong as one that understates it.
    entry.context_window = *context;
    entry.max_output_tokens = *output;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_modalities_for_dynamic_provider_models() {
        let bunny = lookup("opencode-go", "space-bunny").expect("space-bunny catalog row");
        assert_eq!(bunny.context_window, 524_288);
        assert_eq!(bunny.modalities, vec!["text", "image"]);
        assert!(bunny.reasoning);

        let step = lookup("opencode-go", "step-5-preview-free").expect("step-5 catalog row");
        assert_eq!(step.context_window, 1_000_000);
        assert_eq!(step.max_output_tokens, 65_536);
        assert!(step.modalities.contains(&"image".to_string()));
    }

    #[test]
    fn builtin_snapshot_prices_free_named_rows_only() {
        let index = builtin_index();
        let free = index
            .lookup("opencode-go", "step-5-preview-free")
            .expect("free row");
        assert_eq!(free.cost, Some(ModelCost::FREE));
        let paid = index
            .lookup("opencode-go", "space-bunny")
            .expect("paid row");
        assert_eq!(paid.cost, None);
    }

    #[test]
    fn same_model_resolves_on_any_provider() {
        // A relay/gateway re-exporting the model id must not fall back to the
        // unknown-model defaults.
        let relay = lookup("openai-compatible-my-relay", "space-bunny").expect("global model row");
        assert_eq!(relay.context_window, 524_288);
        assert!(relay.modalities.contains(&"image".to_string()));
        let gw = lookup("openrouter", "step-5-preview-free").expect("global model row");
        assert_eq!(gw.context_window, 1_000_000);
        assert_eq!(gw.max_output_tokens, 65_536);
    }

    #[test]
    fn output_modalities_and_tool_flags_come_from_the_feed_or_stay_unknown() {
        // Built-in snapshot rows carry none of the new fields: unknown,
        // not a guessed ["text"]/false.
        let builtin = lookup("opencode-go", "space-bunny").expect("row");
        assert!(builtin.output_modalities.is_empty());
        assert_eq!(builtin.tool_call, None);
        assert_eq!(builtin.structured_output, None);

        let payload = r#"{
          "alpha":{"models":{"chatty":{
              "limit":{"context":128000,"output":8000},
              "modalities":{"input":["text","image"],"output":["text"]},
              "tool_call":true,"structured_output":true},
            "embedder":{
              "limit":{"context":8192,"output":0},
              "modalities":{"input":["text"],"output":["embedding"]},
              "tool_call":false}}},
          "beta":{"models":{"chatty":{
              "limit":{"context":128000,"output":8000},
              "modalities":{"input":["text"],"output":["text","audio"]},
              "tool_call":true,"structured_output":false}}},
          "gamma":{"models":{"chatty":{
              "limit":{"context":128000,"output":8000},
              "modalities":{"input":["text"],"output":["text"]},
              "tool_call":false,"structured_output":true}}}
        }"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let exact = index.lookup("alpha", "chatty").unwrap();
        assert_eq!(exact.output_modalities, vec!["text"]);
        assert_eq!(exact.tool_call, Some(true));
        assert_eq!(exact.structured_output, Some(true));
        let embedder = index.lookup("alpha", "embedder").unwrap();
        assert_eq!(embedder.output_modalities, vec!["embedding"]);
        assert_eq!(embedder.tool_call, Some(false));
        assert_eq!(embedder.structured_output, None);
        // Relay fallback across disagreeing rows: majority wins for the
        // flags (2x true vs 1x false; structured 2x true vs 1x false),
        // most common output set wins.
        let relay = index.lookup("some-relay", "chatty").unwrap();
        assert_eq!(relay.output_modalities, vec!["text"]);
        assert_eq!(relay.tool_call, Some(true));
        assert_eq!(relay.structured_output, Some(true));
    }

    #[test]
    fn unknown_models_fall_through() {
        assert!(lookup("opencode-go", "not-a-real-model").is_none());
        assert!(lookup("openai", "not-a-real-model").is_none());
    }

    #[test]
    fn measured_free_ids_override_the_feed_placeholder_limits() {
        // The feed's uniform free-tier figures are understatements (see
        // LIMIT_OVERRIDES); the override must win for them and leave every
        // other id alone.
        let payload = r#"{"opencode":{"models":{
            "deepseek-v4.1-flash-free":{"cost":{"input":0,"output":0},
                "limit":{"context":200000,"output":32000},"modalities":{"input":["text","image"]}},
            "glm-5.3-flash-free":{"cost":{"input":0,"output":0},
                "limit":{"context":200000,"output":32000},"modalities":{"input":["text","image","pdf"]}},
            "mimo-v2.6-flash-free":{"cost":{"input":0,"output":0},
                "limit":{"context":200000,"output":32000},"modalities":{"input":["text","image"]}},
            "nemotron-3.5-lightning-free":{"cost":{"input":0,"output":0},
                "limit":{"context":262144,"output":262144},"modalities":{"input":["text"]}},
            "some-other-free":{"cost":{"input":0,"output":0},
                "limit":{"context":123456,"output":1000},"modalities":{"input":["text"]}}}}}"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let read = |model: &str| {
            let mut entry = index.lookup("opencode", model).expect("row");
            apply_limit_override(model, &mut entry);
            (entry.context_window, entry.max_output_tokens)
        };
        assert_eq!(read("deepseek-v4.1-flash-free"), (1_000_000, 384_000));
        assert_eq!(read("glm-5.3-flash-free"), (1_000_000, 131_072));
        assert_eq!(read("mimo-v2.6-flash-free"), (1_048_576, 131_072));
        assert_eq!(read("nemotron-3.5-lightning-free"), (1_000_000, 262_144));
        // An id outside the table keeps exactly what the feed says.
        assert_eq!(read("some-other-free"), (123_456, 1_000));
    }

    #[test]
    fn measured_pdf_support_overrides_the_feed_modalities() {
        // The feed has these two exactly backwards; the override must fix both
        // and leave unrelated ids alone.
        let payload = r#"{"opencode":{"models":{
            "deepseek-v4.1-flash-free":{"cost":{"input":0,"output":0},
                "limit":{"context":200000,"output":32000},"modalities":{"input":["text","image"]}},
            "glm-5.3-flash-free":{"cost":{"input":0,"output":0},
                "limit":{"context":200000,"output":32000},"modalities":{"input":["text","image","video","pdf"]}},
            "other-free":{"cost":{"input":0,"output":0},
                "limit":{"context":100000,"output":1000},"modalities":{"input":["text","pdf"]}}}}}"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let read = |model: &str| {
            let mut entry = index.lookup("opencode", model).expect("row");
            apply_overrides("opencode", model, &mut entry);
            entry.modalities
        };
        assert_eq!(
            read("deepseek-v4.1-flash-free"),
            vec!["text", "image", "pdf"]
        );
        assert_eq!(read("glm-5.3-flash-free"), vec!["text", "image"]);
        // untouched ids keep the feed's own list
        assert_eq!(read("other-free"), vec!["text", "pdf"]);
    }

    #[test]
    fn measured_override_is_exact_not_raise_only() {
        let payload = r#"{"opencode":{"models":{"glm-5.3-flash-free":{"cost":{"input":0,"output":0},
            "limit":{"context":2000000,"output":500000},"modalities":{"input":["text"]}}}}}"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let mut entry = index.lookup("opencode", "glm-5.3-flash-free").unwrap();
        apply_limit_override("glm-5.3-flash-free", &mut entry);
        assert_eq!(
            entry.context_window, 1_000_000,
            "measured value wins both ways"
        );
        assert_eq!(entry.max_output_tokens, 131_072);
    }

    #[test]
    fn models_dev_payload_becomes_rows() {
        let payload = r#"{
          "openai": {"models": {"gpt-4o": {"limit": {"context": 128000, "input": 128000, "output": 16384},
                        "modalities": {"input": ["text", "image"]}, "reasoning": false}}},
          "opencode-go": {"models": {"space-bunny": {"limit": {"context": 1048576, "input": 524288, "output": 524288},
                        "modalities": {"input": ["text", "image", "video"]}, "reasoning": true}}}
        }"#;
        let (index, rows) = Index::from_models_dev(payload).expect("payload parses");
        assert_eq!(rows, 2);
        assert_eq!(index.model_count(), 2);

        // min(context, input) is the effective window; video/audio
        // input modalities are catalog truth and are kept.
        let bunny = index.lookup("opencode-go", "space-bunny").expect("row");
        assert_eq!(bunny.context_window, 524_288);
        assert_eq!(bunny.modalities, vec!["text", "image", "video"]);
        assert!(bunny.reasoning);

        // Cross-provider resolution reads the same model id.
        assert_eq!(index.model_count(), 2);
    }

    #[test]
    fn tier_priced_model_is_not_free_and_missing_caps_are_unknown() {
        // Base $0 + paid context_over_200k tier bills long context.
        let payload = r#"{"relay":{"models":{
          "tiered":{"cost":{"input":0,"output":0,
                     "context_over_200k":{"input":5,"output":5}},
                    "limit":{"context":1000000,"output":1000},
                    "modalities":{"input":["text","video","audio"]}},
          "silent":{"limit":{"context":1000,"output":10}},
          "future-retired":{"limit":{"context":1000,"output":10},
                            "deprecated_at":"2099-01-01"},
          "past-retired":{"limit":{"context":1000,"output":10},
                          "deprecated_at":"2020-01-01"}
        }}}"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let tiered = index.lookup("relay", "tiered").unwrap();
        assert_eq!(tiered.free(), Some(false), "tier price defeats free");
        assert_eq!(tiered.modalities, vec!["text", "video", "audio"]);
        assert!(!tiered.reasoning_known, "missing reasoning field is unknown");
        let silent = index.lookup("relay", "silent").unwrap();
        assert!(silent.modalities.is_empty(), "missing modalities not invented");
        assert!(!silent.reasoning_known);
        assert!(!index.lookup("relay", "future-retired").unwrap().deprecated);
        assert!(index.lookup("relay", "past-retired").unwrap().deprecated);
    }

    #[test]
    fn pricing_is_retained_per_field_not_collapsed_to_a_boolean() {
        let payload = r#"{
          "anthropic": {"models": {"priced": {
              "cost": {"input": 3.0, "output": 15.0, "cache_read": 0.3, "cache_write": 3.75},
              "limit": {"context": 200000, "output": 64000}}}},
          "relay": {"models": {
              "partial": {"cost": {"input": 0.5}, "limit": {"context": 1000, "output": 10}},
              "zero-input-only": {"cost": {"input": 0}, "limit": {"context": 1000, "output": 10}},
              "junk": {"cost": {"input": -1, "output": "free"}, "limit": {"context": 1000, "output": 10}},
              "unpriced": {"limit": {"context": 1000, "output": 10}}}}
        }"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();

        let priced = index.lookup("anthropic", "priced").unwrap();
        let cost = priced.cost.expect("pricing retained");
        assert_eq!(cost.input_per_1m, Some(3.0));
        assert_eq!(cost.output_per_1m, Some(15.0));
        assert_eq!(cost.cache_read_per_1m, Some(0.3));
        assert_eq!(cost.cache_write_per_1m, Some(3.75));
        assert_eq!(priced.free(), Some(false));

        // Partial pricing is kept as published, and a lone zero input
        // cannot settle the free verdict.
        let partial = index.lookup("relay", "partial").unwrap();
        assert_eq!(partial.cost.unwrap().input_per_1m, Some(0.5));
        assert_eq!(partial.cost.unwrap().output_per_1m, None);
        assert_eq!(
            partial.free(),
            Some(false),
            "a charging input price is paid"
        );
        assert_eq!(
            index.lookup("relay", "zero-input-only").unwrap().free(),
            None
        );

        // Unusable or absent cost data is unknown, never free.
        assert_eq!(index.lookup("relay", "junk").unwrap().cost, None);
        assert_eq!(index.lookup("relay", "unpriced").unwrap().free(), None);
    }

    #[test]
    fn blended_price_is_75_25_and_cache_aware() {
        // No cache price: 0.75*2 + 0.25*8 = 3.5.
        let plain = ModelCost::priced(2.0, 8.0, None);
        assert_eq!(plain.blended_per_1m(), Some(3.5));
        // Cache reads at 0.2 halve the input leg: effective input
        // 0.5*2 + 0.5*0.2 = 1.1, blended 0.75*1.1 + 0.25*8 = 2.825.
        let cached = ModelCost::priced(2.0, 8.0, Some(0.2));
        assert!((cached.blended_per_1m().unwrap() - 2.825).abs() < 1e-9);
        // A cache price above the fresh price never penalises.
        let premium = ModelCost::priced(2.0, 8.0, Some(9.0));
        assert_eq!(premium.blended_per_1m(), Some(3.5));
        // Unknown legs stay unknown; explicit zero blends to zero.
        assert_eq!(ModelCost::default().blended_per_1m(), None);
        assert_eq!(ModelCost::FREE.blended_per_1m(), Some(0.0));
        assert_eq!(ModelCost::FREE.free_verdict(), Some(true));
        assert_eq!(ModelCost::default().free_verdict(), Some(false));
    }

    #[test]
    fn model_first_fallback_never_claims_free_or_invents_a_price() {
        // Same id on four providers: free on one, charged on three. The
        // fallback must not call it free, and must not invent a price
        // (a median of other providers' prices billed relays at a rate
        // nobody charged). Disagreement is unknown.
        let payload = r#"{
          "a": {"models": {"shared": {"cost": {"input": 0, "output": 0},
              "limit": {"context": 1000, "output": 10}}}},
          "b": {"models": {"shared": {"cost": {"input": 1, "output": 1},
              "limit": {"context": 1000, "output": 10}}}},
          "c": {"models": {"shared": {"cost": {"input": 9, "output": 9},
              "limit": {"context": 1000, "output": 10}}}},
          "d": {"models": {"shared": {"cost": {"input": 2, "output": 2},
              "limit": {"context": 1000, "output": 10}}}}
        }"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        // Exact provider rows stay precise.
        assert_eq!(index.lookup("a", "shared").unwrap().free(), Some(true));
        assert_eq!(
            index
                .lookup("b", "shared")
                .unwrap()
                .cost
                .unwrap()
                .input_per_1m,
            Some(1.0)
        );
        let fallback = index.lookup("some-relay", "shared").unwrap();
        assert_eq!(fallback.free(), None);
        assert!(fallback.cost.is_none(), "{:?}", fallback.cost);

        // Unanimously free stays free through the fallback.
        let payload = r#"{
          "a": {"models": {"only-free": {"cost": {"input": 0, "output": 0},
              "limit": {"context": 1000, "output": 10}}}},
          "b": {"models": {"only-free": {"cost": {"input": 0, "output": 0},
              "limit": {"context": 1000, "output": 10}}}}
        }"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        assert_eq!(
            index.lookup("some-relay", "only-free").unwrap().free(),
            Some(true)
        );
    }

    #[test]
    fn legacy_boolean_cache_rows_migrate_to_pricing() {
        // A cache written before pricing retention: only `free` booleans.
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        std::fs::write(
            &path,
            r#"{"fetched_at_ms": 1, "rows": [
                {"provider": "opencode", "model": "was-free", "context_window": 1000,
                 "max_output_tokens": 10, "modalities": ["text"], "reasoning": true,
                 "free": true, "deprecated": false},
                {"provider": "opencode", "model": "was-paid", "context_window": 1000,
                 "max_output_tokens": 10, "modalities": ["text"], "reasoning": true,
                 "free": false, "deprecated": false},
                {"provider": "opencode", "model": "was-unknown", "context_window": 1000,
                 "max_output_tokens": 10, "modalities": ["text"], "reasoning": true,
                 "deprecated": false}
            ]}"#,
        )
        .unwrap();
        let (index, _) = load_disk(&path).expect("legacy cache loads");
        assert_eq!(
            index.lookup("opencode", "was-free").unwrap().free(),
            Some(true)
        );
        let paid = index.lookup("opencode", "was-paid").unwrap();
        assert_eq!(
            paid.free(),
            Some(false),
            "known-paid must survive migration"
        );
        assert_eq!(
            paid.cost.unwrap().blended_per_1m(),
            None,
            "amount stays unknown"
        );
        assert_eq!(
            index.lookup("opencode", "was-unknown").unwrap().free(),
            None
        );

        // Re-saving writes the migrated form, and it round-trips.
        save_disk(&path, &index).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("\"free\""),
            "legacy field is not written back: {text}"
        );
        let (reloaded, _) = load_disk(&path).unwrap();
        assert_eq!(
            reloaded.lookup("opencode", "was-paid").unwrap().free(),
            Some(false)
        );
        assert_eq!(
            reloaded.lookup("opencode", "was-free").unwrap().free(),
            Some(true)
        );
    }

    #[test]
    fn disk_cache_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = cache_path(dir.path());
        let (index, _) = Index::from_models_dev(
            r#"{"openai":{"models":{"gpt-4o":{"limit":{"context":128000,"output":16384}}}}}"#,
        )
        .unwrap();
        save_disk(&path, &index).unwrap();
        let (loaded, fetched_at) = load_disk(&path).expect("cache loads");
        assert!(fetched_at > 0);
        let entry = loaded.lookup("openai", "gpt-4o").expect("row");
        assert_eq!(entry.context_window, 128_000);
        assert_eq!(entry.max_output_tokens, 16_384);
    }

    #[test]
    fn stale_detection_uses_ttl() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_millis())
            .unwrap_or(0);
        // A snapshot fetched now is fresh for any positive ttl.
        assert!(!is_stale(now, 24));
        assert!(!is_stale(now, 24 * 365));
        // Older than the ttl is stale.
        assert!(is_stale(now.saturating_sub(25 * 3_600_000), 24));
        assert!(is_stale(0, 24));
    }

    #[test]
    fn cost_usd_prices_each_leg_and_refuses_unknowns() {
        let cost = ModelCost::priced(2.0, 8.0, Some(0.5));
        // 900k fresh + 100k cache-read + 100k output
        let usd = cost.cost_usd(1_000_000, 100_000, 100_000, 0).unwrap();
        assert!((usd - (1.8 + 0.05 + 0.8)).abs() < 1e-9, "{usd}");
        assert_eq!(ModelCost::FREE.cost_usd(100, 100, 0, 0), Some(0.0));
        assert_eq!(
            ModelCost::default().cost_usd(100, 0, 0, 0),
            None,
            "unknown price must not read as free"
        );
    }

    #[test]
    fn empty_feed_parses_to_zero_rows_for_the_sanity_gate() {
        let (index, rows) = Index::from_models_dev("{}").unwrap();
        assert_eq!(rows, 0);
        assert_eq!(index.row_count(), 0);
        assert!(builtin_index().row_count() > 100);
    }

    #[test]
    fn tier_pricing_applies_past_200k_and_fallback_is_not_invented() {
        let payload = r#"{
          "alpha": {"models": {"m": {
              "limit": {"context": 1000000, "output": 8000},
              "cost": {"input": 1.0, "output": 2.0,
                       "context_over_200k": {"input": 2.0, "output": 4.0}}}}},
          "beta": {"models": {"m": {
              "limit": {"context": 1000000, "output": 8000},
              "cost": {"input": 9.0, "output": 9.0}}}}
        }"#;
        let (index, _) = Index::from_models_dev(payload).unwrap();
        let exact = index.lookup("alpha", "m").unwrap();
        let cost = exact.cost.unwrap();
        let small = cost.cost_usd(100_000, 0, 0, 0).unwrap();
        let large = cost.cost_usd(300_000, 0, 0, 0).unwrap();
        assert!((small - 0.1).abs() < 1e-9, "{small}");
        assert!((large - 0.6).abs() < 1e-9, "tier price: {large}");
        // Relay fallback across disagreeing prices: unknown, not a median.
        let relay = index.lookup("some-relay", "m").unwrap();
        assert!(
            relay.cost.is_none(),
            "invented fallback price: {:?}",
            relay.cost
        );
    }
}
