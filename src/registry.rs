//! Static provider registry (parity with `open-sse/config/providerRegistry.ts`
//! and the per-provider registry directories) plus the dynamic
//! `openai-compatible-*` / `anthropic-compatible-*` provider families
//! from `open-sse/services/provider.ts`.

use std::collections::HashMap;
use std::sync::Arc;

/// `openai-compatible-` family prefix (upstream `services/provider.ts`).
pub const OPENAI_COMPATIBLE_PREFIX: &str = "openai-compatible-";

/// Whether an id belongs to a compatible (bring-your-own-endpoint) family:
/// `openai-compatible-*` or `anthropic-compatible-*` (`services/provider.ts`).
///
/// Used by [`Registry::register_dynamic_compatible`] to refuse registering a
/// non-compatible provider through the guarded entry point, and by the
/// executor's `requireCompatibleBaseUrl` guard (#13452).
pub fn is_compatible_id(id: &str) -> bool {
    id.starts_with(OPENAI_COMPATIBLE_PREFIX) || id.starts_with("anthropic-compatible-")
}

/// Wire protocol of a custom (bring-your-own-endpoint) provider. New
/// custom providers carry this explicitly on their connection and use a
/// short slug id (`ew`); the legacy id families
/// (`openai-compatible-ew`, `anthropic-compatible-ew`,
/// `anthropic-compatible-cc-ew`) encode the same kind in the id and
/// keep routing as migration aliases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomProviderKind {
    OpenAi,
    Anthropic,
    ClaudeCode,
    Gemini,
    Responses,
}

impl CustomProviderKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai" => Some(Self::OpenAi),
            "anthropic" => Some(Self::Anthropic),
            "cc" | "claude-code" => Some(Self::ClaudeCode),
            "gemini" | "google" | "google-generative-ai" => Some(Self::Gemini),
            "responses" | "openai-responses" => Some(Self::Responses),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::ClaudeCode => "cc",
            Self::Gemini => "gemini",
            Self::Responses => "responses",
        }
    }

    /// Wire format this kind speaks. The operator's declared kind is
    /// the protocol contract: a stray `apiType`/models-listing format
    /// must not flip a cc/gemini/responses endpoint onto another wire
    /// (that is how an Anthropic-shaped reply was read as OpenAI JSON
    /// and delivered as empty content with 0/0 usage). `OpenAi` stays
    /// unpinned because its apiType matrix (chat/responses/embeddings)
    /// is a legitimate per-connection choice.
    pub fn pinned_format(self) -> Option<ProviderFormat> {
        match self {
            Self::OpenAi => None,
            Self::Anthropic | Self::ClaudeCode => Some(ProviderFormat::Claude),
            Self::Gemini => Some(ProviderFormat::Gemini),
            Self::Responses => Some(ProviderFormat::OpenAIResponses),
        }
    }
}

/// Kind encoded by a legacy compatible-family id, if any.
pub fn legacy_custom_kind(id: &str) -> Option<CustomProviderKind> {
    if id.starts_with("anthropic-compatible-cc-") {
        Some(CustomProviderKind::ClaudeCode)
    } else if id.starts_with("anthropic-compatible-") {
        Some(CustomProviderKind::Anthropic)
    } else if id.starts_with(OPENAI_COMPATIBLE_PREFIX) {
        Some(CustomProviderKind::OpenAi)
    } else {
        None
    }
}

/// Short slug of a provider id: the legacy family prefix stripped
/// (`openai-compatible-ew` -> `ew`), otherwise the id itself. This is
/// both the new custom-provider id shape and its default model prefix.
pub fn short_provider_slug(id: &str) -> &str {
    id.strip_prefix("anthropic-compatible-cc-")
        .or_else(|| id.strip_prefix("anthropic-compatible-"))
        .or_else(|| id.strip_prefix(OPENAI_COMPATIBLE_PREFIX))
        .unwrap_or(id)
}

/// Cloudflare Workers AI ids (catalogue, TS import, quota fetcher spellings).
pub fn is_cloudflare_ai(provider: &str) -> bool {
    matches!(provider, "cloudflare-ai" | "cloudflare" | "cloudflare-workers-ai" | "workers-ai" | "cf")
}

/// OpenAI-compatible Workers AI base for a connection. Imported bases come
/// in three shapes: the TS registry root (`.../client/v4/accounts`), the
/// native run root (`.../accounts/{id}/ai/run`), and the catalogue
/// placeholder (`.../accounts/{account_id}/ai/run`). All normalize to
/// `.../accounts/{id}/ai/v1` using the embedded id or `account_id`.
/// `None` when no account id is known — caller reports that plainly
/// instead of dialing a placeholder.
pub fn cloudflare_ai_base(base: Option<&str>, account_id: Option<&str>) -> Option<String> {
    let embedded = base.and_then(|b| {
        let rest = b.split("/accounts/").nth(1)?;
        let id = rest.split('/').next()?.trim();
        (!id.is_empty() && !id.starts_with('{')).then(|| id.to_string())
    });
    let id = embedded.or_else(|| account_id.map(str::trim).filter(|a| !a.is_empty()).map(str::to_string))?;
    Some(format!("https://api.cloudflare.com/client/v4/accounts/{id}/ai/v1"))
}

/// The full `apiType` matrix a compatible connection can speak, plus `None`
/// meaning "nothing stored" (parity `getOpenAICompatibleType`, upstream
/// `open-sse/services/provider.ts:52-82`).
///
/// Only `Responses` maps onto a distinct wire `ProviderFormat`
/// (`ProviderFormat::OpenAIResponses`); everything else stays on
/// `ProviderFormat::OpenAI` for
/// now, but the resolved value is kept on `RegistryEntry` so the URL builder
/// can key off the embeddings / audio / images / custom-json endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StoredCompatApiType {
    /// Nothing stored / unparseable: resolve via the legacy id segment.
    #[default]
    None,
    /// `openai-responses` | `responses`
    Responses,
    /// `chat` | `openai`
    Chat,
    Embeddings,
    AudioTranscriptions,
    AudioSpeech,
    ImagesGenerations,
    CustomJson,
}

impl StoredCompatApiType {
    /// Parse the raw stored string. Anything outside the fixed matrix returns
    /// `None` (not `Chat`), so callers can distinguish "operator asked for a
    /// type we do not know" from "operator asked for chat".
    pub fn from_raw(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "openai-responses" | "responses" => Self::Responses,
            "chat" | "openai" => Self::Chat,
            "embeddings" => Self::Embeddings,
            "audio-transcriptions" => Self::AudioTranscriptions,
            "audio-speech" => Self::AudioSpeech,
            "images-generations" => Self::ImagesGenerations,
            "custom-json" => Self::CustomJson,
            _ => Self::None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Responses => "responses",
            Self::Chat => "chat",
            Self::Embeddings => "embeddings",
            Self::AudioTranscriptions => "audio-transcriptions",
            Self::AudioSpeech => "audio-speech",
            Self::ImagesGenerations => "images-generations",
            Self::CustomJson => "custom-json",
        }
    }

    /// Whether this type is one of the fixed segments recognized in a legacy
    /// `openai-compatible-<type>-<suffix>` id (parity
    /// `OPENAI_COMPATIBLE_ID_TYPES`, upstream `services/provider.ts:17-24`).
    /// `chat` is deliberately absent: it is only reachable as a configured
    /// apiType or as the fallback, never as a legacy id segment.
    fn legacy_id_segment(self) -> Option<&'static str> {
        match self {
            Self::Responses
            | Self::CustomJson
            | Self::Embeddings
            | Self::AudioTranscriptions
            | Self::AudioSpeech
            | Self::ImagesGenerations => Some(self.as_str()),
            _ => None,
        }
    }

    /// Every fixed legacy id segment, in upstream's precedence order.
    const LEGACY_ID_TYPES: &'static [Self] = &[
        Self::Responses,
        Self::CustomJson,
        Self::Embeddings,
        Self::AudioTranscriptions,
        Self::AudioSpeech,
        Self::ImagesGenerations,
    ];
}

/// Resolve the effective apiType for a compatible provider (parity
/// `getOpenAICompatibleType`, upstream `services/provider.ts:52-82`).
///
/// 1. A non-OpenAI-compatible id never uses this matrix: it is plain chat.
/// 2. A configured apiType from the fixed matrix wins verbatim.
/// 3. Otherwise, anchor a legacy parse of the segment right after the
///    `openai-compatible-` prefix against the same fixed type list, matching
///    the bare type or the type followed by `-`, so an operator suffix like
///    `-chat-my-responses` never flips the resolved type.
pub fn get_openai_compatible_type(
    provider: &str,
    stored: StoredCompatApiType,
) -> StoredCompatApiType {
    // A configured apiType wins for short-slug custom ids too; only the
    // legacy id-segment parse needs the old family prefix.
    if stored != StoredCompatApiType::None {
        return stored;
    }
    if !provider.starts_with(OPENAI_COMPATIBLE_PREFIX) {
        return StoredCompatApiType::Chat;
    }
    let marker = &provider[OPENAI_COMPATIBLE_PREFIX.len()..];
    for candidate in StoredCompatApiType::LEGACY_ID_TYPES {
        if let Some(segment) = candidate.legacy_id_segment() {
            if marker == segment || marker.starts_with(&format!("{segment}-")) {
                return *candidate;
            }
        }
    }
    StoredCompatApiType::Chat
}

/// Wire format spoken by the provider upstream. Named distinctly
/// from the inbound `crate::format::Format`: the two enums share
/// variant names, so an unqualified `Format` was ambiguous at
/// every import site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFormat {
    OpenAI,
    OpenAIResponses,
    Claude,
    Gemini,
}

/// Build the full URL for an `openai-compatible-*` connection (parity:
/// `buildOpenAICompatibleUrl` in `open-sse/services/provider.ts:84-101`).
///
/// `custom-json` keeps the base URL verbatim (its own path and query are the
/// business endpoint). Every other type strips one trailing slash and appends
/// the apiType-specific path. A sanitized `custom_path` wins over the derived
/// default; an invalid one falls through to the default rather than erroring.
/// `StoredCompatApiType::None` (nothing stored / unparseable) resolves as
/// plain chat (`/chat/completions`).
pub fn build_openai_compatible_url(
    base_url: &str,
    api_type: StoredCompatApiType,
    custom_path: Option<&str>,
) -> String {
    if api_type == StoredCompatApiType::CustomJson {
        return base_url.to_string();
    }
    let normalized = base_url.strip_suffix('/').unwrap_or(base_url);
    if let Some(path) = custom_path.and_then(sanitize_path) {
        return format!("{normalized}{path}");
    }
    let path = match api_type {
        StoredCompatApiType::Responses => "/responses",
        StoredCompatApiType::Embeddings => "/embeddings",
        StoredCompatApiType::AudioTranscriptions => "/audio/transcriptions",
        StoredCompatApiType::AudioSpeech => "/audio/speech",
        StoredCompatApiType::ImagesGenerations => "/images/generations",
        StoredCompatApiType::Chat | StoredCompatApiType::None | StoredCompatApiType::CustomJson => {
            "/chat/completions"
        }
    };
    format!("{normalized}{path}")
}

impl ProviderFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderFormat::OpenAI => "openai",
            ProviderFormat::OpenAIResponses => "openai-responses",
            ProviderFormat::Claude => "claude",
            ProviderFormat::Gemini => "gemini",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai-completions" | "chat" | "chat-completions" => Some(Self::OpenAI),
            "openai-responses" | "responses" => Some(Self::OpenAIResponses),
            "claude" | "anthropic" | "anthropic-messages" | "messages" => Some(Self::Claude),
            "gemini" | "google" | "google-generative-ai" => Some(Self::Gemini),
            _ => None,
        }
    }
}

/// Compatibility alias for the pre-rename name. The seed table in
/// `build_static_registry` still spells `Format::…`; migrate those
/// lines when the table is next touched, then delete this alias.
pub type Format = ProviderFormat;

/// Where the credential goes (parity with `authHeader` variants).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthHeader {
    Bearer,
    XApiKey,
    Key,
    XGoogApiKey,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthType {
    Oauth,
    ApiKey,
    Local,
}

#[derive(Debug, Clone)]
pub struct RegistryEntry {
    pub id: String,
    pub aliases: Vec<String>,
    pub format: ProviderFormat,
    pub base_url: String,
    pub auth_header: AuthHeader,
    pub auth_type: AuthType,
    pub is_local: bool,
    /// Force SSE towards the upstream even when the client asked for JSON
    /// (parity: kimi `forceStream:true`); the gateway aggregates back to JSON.
    pub force_stream: bool,
    /// URL suffix appended, e.g. anthropic `?beta=true`.
    pub url_suffix: &'static str,
    /// Extra static headers (e.g. anthropic-version, HTTP-Referer).
    pub extra_headers: Vec<(String, String)>,
    /// Seed models for the catalog.
    pub default_models: Vec<String>,
    /// Override the chat path instead of the format default.
    pub chat_path: Option<String>,
    /// Strip the anthropic-compatible path quirk (cc- family).
    pub is_cc: bool,
    pub passthrough_models: bool,
    /// Resolved `apiType` for `openai-compatible-*` entries (embeddings /
    /// audio / images / custom-json endpoint selection). `None` for every
    /// static provider and for anthropic-compatible families, which keep the
    /// single `/messages` path.
    pub compatible_api_type: StoredCompatApiType,
    /// Dynamically registered `openai-compatible-*` /
    /// `anthropic-compatible-*` connection (`isOpenAICompatible` /
    /// `isAnthropicCompatible` parity). Only these may never fall back to the
    /// public OpenAI/Anthropic API when the operator stored no `baseUrl`
    /// (`requireCompatibleBaseUrl`, #13452).
    pub is_compatible: bool,
    /// Parity: `RegistryEntry.requiresPlainStringContent`
    /// (open-sse/config/providers/shared.ts:271-278). True for strict/naive
    /// OpenAI-compatible facades that reject a single-text-part content array
    /// (`[{ "type": "text", "text": .. }]`) and only accept the plain string.
    /// Read by the Responses→Chat translator to scope its collapse workaround
    /// (open-sse/translator/request/openai-responses.ts:248, 1148-1161).
    pub requires_plain_string_content: bool,
    /// Operator-supplied endpoint (local/self-hosted gateway): no
    /// sourced default exists, base URL must be set upfront.
    pub requires_base_url: bool,
}

impl RegistryEntry {
    /// Honest seed classification for catalog surfaces: a provider with
    /// no seeded models is a probe-able hint (add a credential, then
    /// probe/sync discovers the real roster), never a fake model list.
    /// Every registered provider classifies into exactly one of these;
    /// `seed_classification_covers_every_provider` pins that.
    pub fn seed_classification(&self) -> &'static str {
        if !self.default_models.is_empty() {
            "seeded"
        } else if self.requires_base_url {
            "operator-supplied"
        } else {
            "probeable-hint"
        }
    }

    /// Human label for `seed_classification`, for catalog UIs to render
    /// as-is instead of inventing copy per surface.
    pub fn seed_label(&self) -> &'static str {
        match self.seed_classification() {
            "seeded" => "Seeded models",
            "operator-supplied" => {
                "Operator-supplied endpoint — set its base URL, then probe/sync to discover models"
            }
            _ => "No seeded models — add a key and probe/sync to discover models",
        }
    }
}

fn entry(
    id: &str,
    format: ProviderFormat,
    base_url: &str,
    auth_header: AuthHeader,
    models: &[&str],
) -> RegistryEntry {
    RegistryEntry {
        id: id.to_string(),
        aliases: vec![],
        format,
        base_url: base_url.to_string(),
        auth_header,
        auth_type: AuthType::ApiKey,
        is_local: false,
        force_stream: false,
        url_suffix: "",
        extra_headers: Vec::new(),
        default_models: models.iter().map(|s| s.to_string()).collect(),
        chat_path: None,
        is_cc: false,
        passthrough_models: false,
        compatible_api_type: StoredCompatApiType::None,
        is_compatible: false,
        requires_plain_string_content: false,
        requires_base_url: false,
    }
}

/// Parity: `sanitizePath` (`open-sse/executors/base.ts:191-204`).
///
/// A custom `chatPath` from a connection's `providerSpecificData` is appended
/// to the configured base URL, so it must not be able to escape that host's
/// path. Valid paths start with `/`, carry no `..` traversal segment, no NUL
/// byte, and stay within a sane length. Anything else returns `None` and the
/// caller falls back to the apiType-derived default instead of erroring.
pub fn sanitize_path(raw: &str) -> Option<String> {
    if !raw.starts_with('/') {
        return None;
    }
    if raw.contains('\0') || raw.contains("..") {
        return None;
    }
    if raw.len() > 512 {
        return None;
    }
    Some(raw.to_string())
}

/// `isLocalProvider()` parity: localhost / 127.x / private nets / docker host.
pub fn is_local_hostname(url: &str) -> bool {
    // Parse the host properly: a prefix match classified `127.evil.com`
    // and `192.168.evil.com` as local (rate-limit exempt, local lane).
    let authority = url.split("://").nth(1).unwrap_or(url);
    let authority = authority.split(['/', '?', '#']).next().unwrap_or("");
    // Bracketed IPv6 hosts keep their colons; others split at port.
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        authority.split(':').next().unwrap_or("")
    }
    .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host == "host.docker.internal" {
        return true;
    }
    match host.parse::<std::net::IpAddr>().map(crate::normalize_ip) {
        Ok(std::net::IpAddr::V4(ip)) => {
            ip.is_loopback() || ip.is_private() || ip.is_link_local() || ip.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_unspecified()
        }
        Err(_) => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCapabilities {
    pub context_window: i64,
    pub max_output_tokens: i64,
    /// False when the value is the invented fallback default
    /// (262144/32768): APIs render null, never a guessed number.
    /// Internal routing may still use the default as a bound.
    pub context_known: bool,
    pub output_known: bool,
    pub input: Vec<String>,
    pub supports_vision: bool,
    pub supports_pdf: bool,
    pub supports_reasoning: bool,
    /// False when vision/pdf/reasoning came from name heuristics rather
    /// than a catalog/discovery/override source: APIs render null.
    pub vision_known: bool,
    pub pdf_known: bool,
    pub reasoning_known: bool,
    pub reasoning_efforts: Vec<String>,
    /// Output modalities the model creates (`text`, `image`, `audio`,
    /// …) from catalog/discovery/override data. Empty = unknown; the
    /// APIs render that as `null`, never a guessed `["text"]`.
    pub output: Vec<String>,
    /// Tool/function calling, tri-state: `None` = no source has spoken
    /// for this model (rendered `null`), never inferred from the name.
    pub supports_tools: Option<bool>,
    /// Structured/JSON-schema output, same tri-state honesty.
    pub supports_structured_output: Option<bool>,
    /// Model kind (`chat|decision|extraction|moderation|embedding|...`)
    /// when a source states it or the family is known. None = unknown;
    /// never mint `chat` from text input alone.
    pub kind: Option<String>,
}

/// Cloudflare System One models: decision/extraction, not chat. CF's
/// catalogue labels them Text Generation, so task alone leaks them.
pub fn cloudflare_system_one_kind(model: &str) -> Option<&'static str> {
    match model {
        "@cf/cloudflare/clef" | "@cf/cloudflare/clef-2" | "@cf/cloudflare/clef-flash"
        | "@cf/cloudflare/clef-omni" => Some("decision"),
        "@cf/cloudflare/clairic" | "@cf/cloudflare/clairic-flash" => Some("extraction"),
        _ => None,
    }
}

pub fn known_model_kind(provider: &str, model: &str) -> Option<String> {
    if is_cloudflare_ai(provider) {
        if let Some(k) = cloudflare_system_one_kind(model) {
            return Some(k.to_string());
        }
    }
    let m = model_name(model);
    if m.contains("llama-guard") || m.contains("moderation") {
        return Some("moderation".into());
    }
    None
}

/// Capability values returned by a provider's model discovery endpoint. All
/// fields are optional because OpenAI-compatible listings vary by provider.
///
/// Deserialization is hand-written: listings (including this gateway's own
/// `/v1/models`) emit several spellings of one field side by side, e.g.
/// `contextLength: null, contextWindow: 128000`. Derived serde treats the
/// second spelling as a duplicate field and fails the whole document.
/// Here the first non-null spelling of each field wins; later spellings
/// (and exact duplicate keys) are consumed and ignored. A wrong-typed
/// first non-null value is still an error, never silently skipped.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelMetadata {
    pub format: Option<String>,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input: Option<Vec<String>>,
    pub supports_vision: Option<bool>,
    pub supports_pdf: Option<bool>,
    pub supports_reasoning: Option<bool>,
    pub reasoning_efforts: Option<Vec<String>>,
    /// Output modalities (`text|image|audio|video|pdf|music|embedding|
    /// rerank|search`); absent/`null` = unknown.
    pub output: Option<Vec<String>>,
    pub supports_tools: Option<bool>,
    pub supports_structured_output: Option<bool>,
    pub kind: Option<String>,
}

impl serde::Serialize for ModelMetadata {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut out = serializer.serialize_struct("ModelMetadata", 12)?;
        out.serialize_field("format", &self.format)?;
        out.serialize_field("context_window", &self.context_window)?;
        out.serialize_field("max_output_tokens", &self.max_output_tokens)?;
        out.serialize_field("input", &self.input)?;
        out.serialize_field("supports_vision", &self.supports_vision)?;
        out.serialize_field("supports_pdf", &self.supports_pdf)?;
        out.serialize_field("supports_reasoning", &self.supports_reasoning)?;
        out.serialize_field("reasoning_efforts", &self.reasoning_efforts)?;
        out.serialize_field("output", &self.output)?;
        out.serialize_field("supports_tools", &self.supports_tools)?;
        out.serialize_field("supports_structured_output", &self.supports_structured_output)?;
        out.serialize_field("kind", &self.kind)?;
        out.end()
    }
}

impl<'de> serde::Deserialize<'de> for ModelMetadata {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ModelMetadata;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a model metadata object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ModelMetadata, A::Error> {
                let mut out = ModelMetadata::default();
                while let Some(key) = map.next_key::<String>()? {
                    // First non-null spelling wins per field; a later
                    // spelling is consumed without type-checking it
                    // against a value that is already settled.
                    macro_rules! take {
                        ($slot:expr) => {
                            if $slot.is_none() {
                                $slot = map.next_value()?;
                            } else {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        };
                    }
                    match key.as_str() {
                        "format" | "api" | "wireFormat" => take!(out.format),
                        "context_window" | "contextWindow" | "contextLength"
                        | "context_length" => take!(out.context_window),
                        "max_output_tokens" | "maxOutputTokens" | "max_tokens"
                        | "maxTokens" => take!(out.max_output_tokens),
                        "input" => take!(out.input),
                        "supports_vision" | "supportsVision" => take!(out.supports_vision),
                        "supports_pdf" | "supportsPdf" => take!(out.supports_pdf),
                        "supports_reasoning" | "supportsReasoning" => {
                            take!(out.supports_reasoning)
                        }
                        "reasoning_efforts" | "reasoningEfforts" | "thinkingLevels" => {
                            take!(out.reasoning_efforts)
                        }
                        "output" | "outputModalities" | "output_modalities" => {
                            take!(out.output)
                        }
                        "supports_tools" | "supportsTools" | "tool_call" | "toolCall" => {
                            take!(out.supports_tools)
                        }
                        "supports_structured_output" | "supportsStructuredOutput"
                        | "structured_output" | "structuredOutput" => {
                            take!(out.supports_structured_output)
                        }
                        "kind" | "type" | "category" => take!(out.kind),
                        _ => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

impl ModelCapabilities {
    pub fn apply_metadata(&mut self, metadata: &ModelMetadata) {
        let input_declared = metadata.input.as_ref().is_some_and(|v| !v.is_empty());
        if let Some(v) = metadata.context_window.filter(|v| *v > 0) {
            self.context_window = v;
            self.context_known = true;
        }
        if let Some(v) = metadata.max_output_tokens.filter(|v| *v > 0) {
            self.max_output_tokens = v;
            self.output_known = true;
        }
        if let Some(v) = &metadata.input {
            if !v.is_empty() {
                self.input = v.clone();
            }
        }
        if let Some(v) = metadata.supports_vision {
            self.supports_vision = v;
            self.vision_known = true;
        }
        if let Some(v) = metadata.supports_pdf {
            self.supports_pdf = v;
            self.pdf_known = true;
        }
        if let Some(v) = metadata.supports_reasoning {
            self.supports_reasoning = v;
            self.reasoning_known = true;
        }
        if let Some(v) = &metadata.reasoning_efforts {
            self.reasoning_efforts = v.clone();
        }
        if let Some(v) = &metadata.output {
            if !v.is_empty() {
                self.output = v.clone();
            }
        }
        if let Some(v) = metadata.supports_tools {
            self.supports_tools = Some(v);
        }
        if let Some(v) = metadata.supports_structured_output {
            self.supports_structured_output = Some(v);
        }
        if let Some(v) = &metadata.kind {
            if !v.is_empty() {
                self.kind = Some(v.clone());
            }
        }
        if !self.supports_reasoning {
            self.reasoning_efforts.clear();
        }
        if !input_declared && self.supports_vision && !self.input.iter().any(|v| v == "image") {
            self.input.push("image".into());
        }
        if !input_declared && self.supports_pdf && !self.input.iter().any(|v| v == "pdf") {
            self.input.push("pdf".into());
        }
        if !self.supports_vision {
            self.input.retain(|v| v != "image");
        }
        if !self.supports_pdf {
            self.input.retain(|v| v != "pdf");
        }
    }
}

fn model_name(model: &str) -> String {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase()
}

/// Model-aware context window. Provider defaults are deliberately conservative;
/// named model families override them when their public capability is known.
pub fn model_context_length(provider: &str, model: &str) -> i64 {
    let m = model_name(model);
    if m.starts_with("gpt-5.6") {
        return 1_000_000;
    }
    if m.starts_with("gpt-4.1") {
        return 1_047_576;
    }
    if m.starts_with("gpt-4o") {
        return 128_000;
    }
    if m.starts_with("o3") || m.starts_with("o4") {
        return 200_000;
    }
    if m.starts_with("gpt-5") {
        return 400_000;
    }
    if m.contains("claude-sonnet-4-5") || m.contains("claude-sonnet-4.5") {
        return 1_000_000;
    }
    if m.contains("deepseek-v4") {
        return 1_000_000;
    }
    if m.contains("kimi-k3") {
        return 1_000_000;
    }
    if m.contains("glm-5.2") || m.contains("glm-5.3") {
        return 1_000_000;
    }
    if m.contains("qwen3.6")
        || m.contains("qwen3.7")
        || m.contains("qwen3.8")
        || m.contains("qwen3-plus")
        || m.contains("qwen3-max")
    {
        return 1_000_000;
    }
    match provider.to_ascii_lowercase().as_str() {
        "anthropic" | "zai" => 200_000,
        "gemini" => 1_048_576,
        "openai" => 128_000,
        "groq" => 131_072,
        "deepseek" => 64_000,
        "kimi" => 262_144,
        "glm" => 131_072,
        _ => 262_144,
    }
}

pub fn model_max_output_tokens(provider: &str, model: &str) -> i64 {
    let m = model_name(model);
    if m.starts_with("gpt-5.6") || m.starts_with("gpt-5") {
        return 128_000;
    }
    if m.starts_with("gpt-4.1") {
        return 32_768;
    }
    if m.starts_with("gpt-4o") {
        return 16_384;
    }
    if m.starts_with("o3") || m.starts_with("o4") {
        return 100_000;
    }
    if m.contains("deepseek-v4") {
        return 384_000;
    }
    if m.contains("kimi-k3") {
        return 131_072;
    }
    if m.contains("glm-5") {
        return 131_072;
    }
    if m.contains("gemini") {
        return 65_536;
    }
    if m.contains("claude") {
        return 64_000;
    }
    match provider.to_ascii_lowercase().as_str() {
        "deepseek" => 8_192,
        "kimi" => 262_144,
        _ => 32_768,
    }
}

/// Context window when a family/provider rule actually knows it;
/// `None` for the invented fallback default.
pub fn model_context_length_known(provider: &str, model: &str) -> Option<i64> {
    let v = model_context_length(provider, model);
    let m = model_name(model);
    let known_family = m.starts_with("gpt-")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("claude-sonnet-4")
        || m.contains("deepseek-v4")
        || m.contains("kimi-k3")
        || m.contains("glm-5")
        || m.contains("qwen3.6")
        || m.contains("qwen3.7")
        || m.contains("qwen3.8")
        || m.contains("qwen3-plus")
        || m.contains("qwen3-max");
    let known_provider = matches!(
        provider.to_ascii_lowercase().as_str(),
        "anthropic" | "zai" | "gemini" | "openai" | "groq" | "deepseek" | "kimi" | "glm"
    );
    (known_family || known_provider).then_some(v)
}

/// Max output when a family/provider rule actually knows it.
pub fn model_max_output_tokens_known(provider: &str, model: &str) -> Option<i64> {
    let v = model_max_output_tokens(provider, model);
    let m = model_name(model);
    let known_family = m.starts_with("gpt-")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.contains("deepseek-v4")
        || m.contains("kimi-k3")
        || m.contains("glm-5")
        || m.contains("gemini")
        || m.contains("claude");
    let known_provider = matches!(provider.to_ascii_lowercase().as_str(), "deepseek" | "kimi");
    (known_family || known_provider).then_some(v)
}

pub fn model_supports_reasoning(provider: &str, model: &str) -> bool {
    let m = model_name(model);
    if m.contains("embedding") || m.contains("moderation") || m.contains("rerank") {
        return false;
    }
    m.contains("reason")
        || m.contains("thinking")
        || m.starts_with("o1")
        || m.starts_with("o3")
        || m.starts_with("o4")
        || m.starts_with("gpt-5")
        || m.contains("qwen3")
        || m.contains("qwq")
        || m.contains("glm-4.5")
        || m.contains("glm-4.6")
        || m.contains("glm-4.7")
        || m.contains("glm-5")
        || m.contains("deepseek-v4")
        || m.contains("claude-3-7")
        || m.contains("claude-3.7")
        || m.contains("claude-4")
        || m.contains("claude-opus-4")
        || m.contains("claude-sonnet-4")
        || m.contains("claude-haiku-4")
        || (provider.eq_ignore_ascii_case("gemini") && (m.contains("2.5") || m.contains("3.")))
}

pub fn model_reasoning_efforts(provider: &str, model: &str) -> Vec<String> {
    if !model_supports_reasoning(provider, model) {
        return Vec::new();
    }
    provider_reasoning_efforts(provider, model)
}

/// Family-level selectable efforts for a model known to reason, even when its
/// id carries no recognizable vocabulary (newly published models).
pub fn provider_reasoning_efforts(provider: &str, model: &str) -> Vec<String> {
    let p = provider.to_ascii_lowercase();
    let m = model_name(model);
    if p == "anthropic" || m.contains("claude") {
        return vec!["off", "low", "medium", "high"]
            .into_iter()
            .map(String::from)
            .collect();
    }
    if p == "gemini" || m.contains("gemini") {
        return ["off", "minimal", "low", "medium", "high"]
            .into_iter()
            .map(String::from)
            .collect();
    }
    if p == "deepseek"
        || m.contains("deepseek")
        || m.contains("kimi-k3")
        || m.contains("glm")
        || m.contains("qwen3")
    {
        return ["off", "low", "high", "max"]
            .into_iter()
            .map(String::from)
            .collect();
    }
    if m.starts_with("gpt-5.6") {
        return ["off", "low", "medium", "high", "xhigh", "max"]
            .into_iter()
            .map(String::from)
            .collect();
    }
    ["off", "low", "medium", "high"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// Best-effort vision capability used for catalog metadata and combo routing.
/// Compatible providers are treated as capable only when the model family is
/// known or the endpoint is an explicitly compatible relay.
pub fn supports_vision(provider: &str, model: &str) -> bool {
    let m = model_name(model);
    let p = provider.to_ascii_lowercase();
    if m.contains("embedding") || m.contains("moderation") || m.contains("rerank") {
        return false;
    }
    if m.contains("vision")
        || m.contains("-vl")
        || m.contains("_vl")
        || m.contains("pixtral")
        || m.contains("image")
    {
        return true;
    }
    if m.contains("claude")
        || m.contains("gemini")
        || m.contains("gpt-4")
        || m.contains("gpt-5")
        || m.contains("grok")
    {
        return true;
    }
    match p.as_str() {
        "anthropic" | "gemini" | "openai" | "xai" => {
            m.contains("claude")
                || m.contains("gemini")
                || m.contains("gpt-4")
                || m.contains("gpt-5")
                || m.contains("grok")
        }
        _ if p.starts_with("openai-compatible-") || p.starts_with("anthropic-compatible-") => {
            // A compatible relay may front a model catalog unavailable to the
            // gateway. Preserve the historical pass-through behavior for it;
            // static providers remain model-specific and fail closed.
            true
        }
        "qwen" | "dashscope" => {
            m.contains("qwen-vl") || m.contains("qwen2-vl") || m.contains("qwen3-vl")
        }
        "mistral" => m.contains("large") || m.contains("pixtral"),
        "groq" => m.contains("vision") || m.contains("qwen3.8"),
        "deepseek" | "glm" | "kimi" => m.contains("vl") || m.contains("vision"),
        _ => false,
    }
}

pub fn supports_pdf(provider: &str, model: &str) -> bool {
    let m = model_name(model);
    if (provider.starts_with("openai-compatible-") || provider.starts_with("anthropic-compatible-"))
        && !m.contains("embedding")
        && !m.contains("moderation")
        && !m.contains("rerank")
    {
        return true;
    }
    supports_vision(provider, model)
        && (provider.eq_ignore_ascii_case("anthropic")
            || provider.eq_ignore_ascii_case("gemini")
            || m.contains("gpt-4.1")
            || m.contains("gpt-5")
            || m.contains("claude")
            || m.contains("gemini"))
}

pub fn capabilities(provider: &str, model: &str) -> ModelCapabilities {
    let vision = supports_vision(provider, model);
    let pdf = supports_pdf(provider, model);
    let mut input = vec!["text".to_string()];
    if vision {
        input.push("image".into());
    }
    if pdf {
        input.push("pdf".into());
    }
    let mut caps = ModelCapabilities {
        context_window: model_context_length(provider, model),
        max_output_tokens: model_max_output_tokens(provider, model),
        context_known: model_context_length_known(provider, model).is_some(),
        output_known: model_max_output_tokens_known(provider, model).is_some(),
        input,
        supports_vision: vision,
        supports_pdf: pdf,
        supports_reasoning: model_supports_reasoning(provider, model),
        vision_known: false,
        pdf_known: false,
        reasoning_known: false,
        reasoning_efforts: model_reasoning_efforts(provider, model),
        // No name heuristics for these: catalog, discovery or an
        // operator override must speak, else they stay unknown.
        output: Vec::new(),
        supports_tools: None,
        supports_structured_output: None,
        kind: known_model_kind(provider, model),
    };
    // Providers whose upstream listing carries no limits or modalities resolve
    // from the shared model catalog so newly published models stay accurate.
    if let Some(entry) = crate::model_catalog::lookup(provider, model) {
        if entry.context_window > 0 {
            caps.context_window = entry.context_window;
            caps.context_known = true;
        }
        if entry.max_output_tokens > 0 {
            caps.max_output_tokens = entry.max_output_tokens;
            caps.output_known = true;
        }
        if !entry.modalities.is_empty() {
            caps.input = entry.modalities.clone();
            caps.supports_vision = entry.modalities.iter().any(|m| m == "image");
            caps.supports_pdf = entry.modalities.iter().any(|m| m == "pdf");
            caps.vision_known = true;
            caps.pdf_known = true;
        }
        // The catalog speaks for reasoning only when the feed carried
        // the field: a published `reasoning: false` overrides the name
        // heuristic, but a missing field is unknown, not "no".
        if entry.reasoning_known {
            caps.supports_reasoning = entry.reasoning;
            caps.reasoning_known = true;
            if entry.reasoning && caps.reasoning_efforts.is_empty() {
                caps.reasoning_efforts = provider_reasoning_efforts(provider, model);
            }
            if !entry.reasoning {
                caps.reasoning_efforts.clear();
            }
        }
        if !entry.output_modalities.is_empty() {
            caps.output = entry.output_modalities.clone();
        }
        if entry.tool_call.is_some() {
            caps.supports_tools = entry.tool_call;
        }
        if entry.structured_output.is_some() {
            caps.supports_structured_output = entry.structured_output;
        }
    }
    if caps.max_output_tokens > caps.context_window && caps.context_window > 0 {
        caps.max_output_tokens = caps.context_window;
    }
    if model == "search" && crate::search::SearchKind::for_provider(provider).is_some() {
        caps.output = vec!["search".to_string()];
    }
    caps
}

/// Build the static registry table: HTTP API-key providers plus Codex and
/// Antigravity subscription OAuth. Other providers may still need cookie/web
/// executors, stdio/websocket transports, custom key headers or non-HTTP
/// formats, plus the dynamic `openai-compatible-*` /
/// `anthropic-compatible-*` families for the long tail).
/// The static registry table, built once per process. Rebuilding it cost
/// ~62us (hundreds of String/Vec allocations) and it was rebuilt on
/// request paths (admin delete, effective-registry construction, env-key
/// scan) for a table that never changes. Entries are shared `Arc`s so a
/// `Registry` built from them clones pointers, not entries.
pub fn static_registry() -> &'static [std::sync::Arc<RegistryEntry>] {
    static REGISTRY: std::sync::OnceLock<Vec<std::sync::Arc<RegistryEntry>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(|| {
        build_static_registry()
            .into_iter()
            .map(std::sync::Arc::new)
            .collect()
    })
}

fn build_static_registry() -> Vec<RegistryEntry> {
    let mut v = Vec::new();
    let mut e = entry("codex", Format::OpenAIResponses,
        "https://chatgpt.com/backend-api/codex", AuthHeader::Bearer,
        &["gpt-5.4", "gpt-5.3-codex", "gpt-5.3-codex-spark", "gpt-5.2-codex"]);
    e.auth_type = AuthType::Oauth;
    e.force_stream = true;
    v.push(e);

    // Every model on Cloud Code, including Claude, uses Gemini wire format.
    let mut e = entry("antigravity", Format::Gemini,
        "https://daily-cloudcode-pa.googleapis.com", AuthHeader::Bearer,
        &["gemini-3.1-pro-high", "gemini-3.1-pro-low", "gemini-3-flash",
          "claude-sonnet-4-6", "claude-opus-4-6-thinking"]);
    e.auth_type = AuthType::Oauth;
    e.force_stream = true;
    e.aliases = vec!["agy".into()];
    v.push(e);

    let mut e = entry("anthropic", Format::Claude, "https://api.anthropic.com/v1", AuthHeader::XApiKey,
        &["claude-sonnet-4-5-20250929", "claude-opus-4-1-20250529", "claude-haiku-4-5-20251001", "claude-3-5-haiku-20241022"]);
    e.url_suffix = "?beta=true";
    e.extra_headers
        .push(("anthropic-version".into(), "2023-06-01".into()));
    e.aliases = vec!["claude".into()];
    v.push(e);

    let mut e = entry(
        "openai",
        Format::OpenAI,
        "https://api.openai.com/v1",
        AuthHeader::Bearer,
        &[
            "gpt-5.2",
            "gpt-5.1",
            "gpt-5",
            "gpt-4.1",
            "gpt-4o",
            "gpt-4o-mini",
            "o3",
            "o4-mini",
        ],
    );
    // ApiKey, not Oauth: codex/antigravity are the subscription OAuth
    // executors. Oauth here only bought the OAuth breaker profile
    // (fixed 60s rate-limit cooldown instead of honouring Retry-After).
    e.auth_type = AuthType::ApiKey;
    e.aliases = vec!["gpt".into()];
    v.push(e);

    let mut e = entry(
        "gemini",
        Format::Gemini,
        "https://generativelanguage.googleapis.com/v1beta",
        AuthHeader::XGoogApiKey,
        &[
            "gemini-3-pro-preview",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemini-2.5-flash-lite",
        ],
    );
    e.aliases = vec!["google".into(), "bard".into()];
    v.push(e);

    let mut e = entry(
        "glm",
        Format::OpenAI,
        "https://api.z.ai/api/coding/paas/v4/chat/completions",
        AuthHeader::Bearer,
        &["glm-4.6", "glm-4.5", "glm-4.5-air", "glm-4.5-flash"],
    );
    e.aliases = vec!["zhipu".into(), "bigmodel".into()];
    v.push(e);

    // GLM split: `glm` is the Coding Plan endpoint
    // (/api/coding/paas/v4); general pay-as-you-go keys belong on
    // /api/paas/v4. Keeping `glm` on coding (flipping would break /
    // mis-bill Coding Plan accounts) and adding the explicit split.
    v.push(entry(
        "glm-paas",
        Format::OpenAI,
        "https://api.z.ai/api/paas/v4/chat/completions",
        AuthHeader::Bearer,
        &["glm-4.6", "glm-4.5", "glm-4.5-air", "glm-4.5-flash"],
    ));

    let mut e = entry(
        "zai",
        Format::Claude,
        "https://api.z.ai/api/anthropic/v1",
        AuthHeader::XApiKey,
        &["glm-4.6", "glm-4.5"],
    );
    e.url_suffix = "?beta=true";
    e.extra_headers
        .push(("anthropic-version".into(), "2023-06-01".into()));
    e.aliases = vec!["z.ai".into()];
    v.push(e);

    let mut e = entry(
        "kimi",
        Format::OpenAI,
        "https://api.moonshot.ai/v1",
        AuthHeader::Bearer,
        &["kimi-k2-thinking", "kimi-k2-0905-preview", "kimi-latest"],
    );
    e.force_stream = true;
    e.aliases = vec!["moonshot".into()];
    v.push(e);

    v.push(entry(
        "deepseek",
        Format::OpenAI,
        "https://api.deepseek.com/v1",
        AuthHeader::Bearer,
        &["deepseek-chat", "deepseek-reasoner"],
    ));

    // NB: OpenRouter only accepts its routers or provider-prefixed slugs —
    // a bare id (e.g. gpt-4o-mini) is a 404, so the probe default must be one.
    // `openrouter/free` first: the paid `auto` router answers 402 for the
    // common free-only key, which reads as a broken connection in tests.
    let mut e = entry(
        "openrouter",
        Format::OpenAI,
        "https://openrouter.ai/api/v1",
        AuthHeader::Bearer,
        &["openrouter/free", "auto"],
    );
    e.extra_headers.push((
        "HTTP-Referer".into(),
        "https://github.com/diegosouzapw/OmniRoute".into(),
    ));
    e.extra_headers.push(("X-Title".into(), "OmniRoute".into()));
    // OpenRouter multiplexes hundreds of independent upstream models behind one
    // connection/API key. Without `passthroughModels`, a per-model failure (a
    // 404 "No endpoints found" for one dead or renamed id, or one model's
    // request-capability refusal) cools the whole provider and poisons every
    // OTHER OpenRouter model on the same key for the cooldown window (#19686).
    e.passthrough_models = true;
    v.push(e);

    // OpenCode tiers (parity: open-sse/config/providers/registry/opencode/*):
    // openai format + Bearer against the inference/go bases. The inference base is
    // `.../inference/v1` (NOT `.../inference/openai/v1`): this one serves
    // `/chat/completions`, `/responses`, `/messages` and `/models`, so both dispatch
    // and model sync keep working from a single base.
    // `opencode` and `opencode-zen` use the inference surface; `opencode-go` keeps the Go tier base.
    v.push(entry(
        "opencode",
        Format::OpenAI,
        "https://opencode.ai/inference/v1",
        AuthHeader::Bearer,
        &[
            "big-pickle",
            "muse-spark-1.2",
            "muse-spark-1.2-contributor-free",
            "muse-spark-1.3",
            "muse-spark-1.3-contributor-free",
            "deepseek-v4-flash-free",
            "mimo-v2.5-free",
            "hy3-free",
            "nemotron-3-ultra-free",
            "north-mini-code-free",
        ],
    ));
    v.push(entry(
        "opencode-zen",
        Format::OpenAI,
        "https://opencode.ai/inference/v1",
        AuthHeader::Bearer,
        &[
            "big-pickle",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
            "gpt-5.3-codex-spark",
            "gpt-5.1",
            "claude-fable-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-haiku-4-5",
            "gemini-3.7-flash",
            "gemini-3.5-flash-lite",
            "gemini-3.1-pro",
            "gemini-3-flash",
            "grok-build-0.1",
            "grok-4.6",
            "muse-spark-1.2",
            "muse-spark-1.2-contributor-free",
            "muse-spark-1.3",
            "muse-spark-1.3-contributor-free",
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "glm-5.2",
            "minimax-m3",
            "kimi-k3",
            "deepseek-v4-flash-free",
            "mimo-v2.5-free",
            "hy3-free",
            "nemotron-3-ultra-free",
            "nemotron-3.5-lightning-free",
            "laguna-s-2.1-free",
        ],
    ));
    v.push(entry(
        "opencode-go",
        Format::OpenAI,
        "https://opencode.ai/zen/go/v1",
        AuthHeader::Bearer,
        &[
            "glm-5.2",
            "glm-5.2-high",
            "glm-5.2-max",
            "glm-5.1",
            "glm-5",
            "kimi-k2.6",
            "kimi-k2.5",
            "kimi-k3",
            "kimi-k3-max",
            "mimo-v2.5-pro",
            "mimo-v2.5",
            "mimo-v2.5-high",
            "mimo-v2.5-max",
            "minimax-m3",
            "minimax-m2.7",
            "minimax-m2.5",
            "qwen3.7-max",
            "qwen3.7-max-high",
            "qwen3.7-max-max",
            "qwen3.7-plus",
            "qwen3.7-plus-high",
            "qwen3.7-plus-max",
            "qwen3.6-plus-high",
            "qwen3.6-plus-max",
            "hy3",
            "hy3-none",
            "hy3-low",
            "hy3-high",
            "hy3-preview",
            "muse-spark-1.2-contributor",
            "muse-spark-1.2-contributor-minimal",
            "muse-spark-1.2-contributor-low",
            "muse-spark-1.2-contributor-medium",
            "muse-spark-1.2-contributor-high",
            "muse-spark-1.2-contributor-xhigh",
            "muse-spark-1.3-contributor",
            "muse-spark-1.3-contributor-minimal",
            "muse-spark-1.3-contributor-low",
            "muse-spark-1.3-contributor-medium",
            "muse-spark-1.3-contributor-high",
            "muse-spark-1.3-contributor-xhigh",
            "grok-4.5",
            "grok-4.5-low",
            "grok-4.5-medium",
            "grok-4.5-high",
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "gpt-5.6-luna",
            "ox-alpha-free",
        ],
    ));

    // Command Code: OpenAI-shaped `/chat/completions` under `/provider/v1`, but
    // `/models` advertises 97 ids whose `supported_endpoints` differ — the
    // Claude ids are `/messages` only and the GPT-6 family needs a higher plan
    // (MODEL_NOT_IN_PLAN), so the probe default is an id that answers on this
    // endpoint with a basic key. Without a registry entry the connection could
    // neither be tested nor synced ("provider 'command-code' not registered").
    v.push(entry(
        "command-code",
        Format::OpenAI,
        "https://api.commandcode.ai/provider/v1",
        AuthHeader::Bearer,
        &[
            "deepseek/deepseek-v4-flash-fast",
            "z-ai/glm-5.3-flash",
            "zai-org/GLM-5.3",
        ],
    ));

    // Groq shut llama-3.1-8b-instant / llama-3.3-70b-versatile down on
    // free/developer tiers 2026-08-16 (console.groq.com/docs/deprecations);
    // gpt-oss-20b is the cheap replacement and the probe default.
    v.push(entry(
        "groq",
        Format::OpenAI,
        "https://api.groq.com/openai/v1",
        AuthHeader::Bearer,
        &[
            "openai/gpt-oss-20b",
            "openai/gpt-oss-120b",
            "qwen/qwen3.8-27b",
        ],
    ));

    v.push(entry(
        "xai",
        Format::OpenAI,
        "https://api.x.ai/v1",
        AuthHeader::Bearer,
        &["grok-4", "grok-3", "grok-3-mini"],
    ));

    // Bulk-extracted API-key providers (parity: open-sse/config/providers/registry/*).
    // Included only when the entry is plain HTTP: format openai/openai-responses/claude/gemini,
    // executor default (plain) or openai-compatible, authType apikey/optional/none, a baseUrl,
    // and a representable key header (bearer/authorization/x-api-key/none). Deliberately
    // excluded: oauth/cookie/web executors, stdio/websocket bases, custom key headers
    // (oneminai/ideogram), and unsupported formats (cursor/kiro/clova/magnific-image/custom).
    let mut e = entry("agentrouter", Format::Claude, "https://agentrouter.org/v1/messages", AuthHeader::XApiKey, &["gpt-5.6-sol", "claude-opus-4-8", "claude-opus-5"]);
    e.extra_headers.push(("anthropic-version".into(), "2023-06-01".into()));
    e.chat_path = Some("".into());
    v.push(e);
    v.push(entry(
        "agnes",
        Format::OpenAI,
        "https://apihub.agnes-ai.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["agnes-2.0-flash", "agnes-2.5-flash"],
    ));
    v.push(entry(
        "ai21",
        Format::OpenAI,
        "https://api.ai21.com/studio/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "aimlapi",
        Format::OpenAI,
        "https://api.aimlapi.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "gpt-4o",
            "claude-3-5-sonnet-20241022",
            "gemini-1.5-pro",
            "meta-llama/Meta-Llama-3.1-70B-Instruct-Turbo",
            "deepseek-chat",
            "mistral-large-latest",
        ],
    );
    e.aliases = vec!["aiml".into()];
    v.push(e);
    let mut e = entry(
        "alibaba",
        Format::OpenAI,
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["ali".into()];
    v.push(e);
    let mut e = entry(
        "alibaba-cn",
        Format::OpenAI,
        "https://dashscope.aliyuncs.com/compatible-mode/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["ali-cn".into()];
    v.push(e);
    let mut e = entry(
        "ant-ling",
        Format::OpenAI,
        "https://api.ant-ling.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["Ling-2.6-1T", "Ring-2.6-1T", "Ling-2.6-flash"],
    );
    e.aliases = vec!["ling".into()];
    v.push(e);
    let mut e = entry(
        "api-airforce",
        Format::OpenAI,
        "https://api.airforce/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "x-ai/grok-3",
            "x-ai/grok-2-1212",
            "anthropic/claude-3.7-sonnet",
            "qwen/qwen3-32b",
            "moonshot/kimi-k2.6",
            "google/gemini-2.5-flash",
            "deepseek/deepseek-v3",
        ],
    );
    e.aliases = vec!["af".into()];
    v.push(e);
    v.push(entry(
        "bai",
        Format::OpenAI,
        "https://api.b.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "baichuan",
        Format::OpenAI,
        "https://api.baichuan-ai.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "Baichuan4-Turbo",
            "Baichuan4-Air",
            "Baichuan4",
            "Baichuan3-Turbo",
            "Baichuan3-Turbo-128k",
        ],
    ));
    v.push(entry(
        "baidu",
        Format::OpenAI,
        "https://qianfan.baidubce.com/v2/chat/completions",
        AuthHeader::Bearer,
        &[
            "ernie-5.1",
            "ernie-5.0",
            "ernie-x1.1",
            "ernie-4.5-turbo-128k",
            "ernie-4.5-turbo-32k",
            "ernie-4.5-turbo-vl",
            "ernie-4.5-21b-a3b",
            "ernie-4.5-0.3b",
            "ernie-4.0-8k",
            "ernie-4.0-turbo-128k",
            "ernie-4.0-turbo-8k",
            "ernie-3.5-8k",
            "ernie-speed-128k",
            "ernie-speed-8k",
            "ernie-lite-8k",
            "ernie-tiny-8k",
        ],
    ));
    let mut e = entry(
        "bailian-coding-plan",
        Format::Claude,
        "https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1",
        AuthHeader::XApiKey,
        &[],
    );
    e.aliases = vec!["bcp".into()];
    e.extra_headers
        .push(("anthropic-version".into(), "2023-06-01".into()));
    e.chat_path = Some("/messages".into());
    v.push(e);
    v.push(entry(
        "baseten",
        Format::OpenAI,
        "https://inference.baseten.co/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "bazaarlink",
        Format::OpenAI,
        "https://bazaarlink.ai/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "auto:free",
            "claude-opus-4.7",
            "claude-sonnet-4.6",
            "claude-haiku-4.5",
            "gpt-5.5",
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.4-nano",
            "grok-4.3",
            "grok-4.20",
            "gemini-3.1-pro-preview",
            "gemini-3-flash-preview",
            "gemini-3.1-flash-lite-preview",
            "gemma-4-31b-it",
            "gemma-4-26b-a4b-it",
            "deepseek-v3.2",
            "kimi-k2.6",
            "kimi-k2.5",
            "glm-5.1",
            "glm-5",
            "mimo-v2.5-pro",
            "mimo-v2.5",
            "minimax-m3",
            "minimax-m2.7",
            "minimax-m2.5",
            "llama-4-maverick",
            "llama-4-scout",
            "llama-3.3-70b-instruct",
            "qwen3.6-plus",
            "mistral-large-2512",
            "mistral-medium-3.1",
            "mistral-small-2603",
            "nemotron-3-super-120b-a12b",
        ],
    );
    e.aliases = vec!["bzl".into()];
    v.push(e);
    let mut e = entry(
        "blackbox",
        Format::OpenAI,
        "https://api.blackbox.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "claude-fable-5",
            "claude-opus-4.8",
            "claude-sonnet-5",
            "claude-sonnet-4.6",
            "gpt-5.5",
            "gpt-5.4-pro",
            "gpt-5.4",
            "gpt-5.3-codex",
            "gpt-5.4-nano",
            "deepseek-v4-flash",
            "grok-4.3",
        ],
    );
    e.aliases = vec!["bb".into()];
    v.push(e);
    let mut e = entry(
        "bluesminds",
        Format::OpenAI,
        "https://api.bluesminds.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-4.1",
            "gpt-4.1-mini",
            "gpt-4.1-nano",
            "claude-sonnet-4-5",
            "claude-haiku-4-5",
            "gemini-2.0-flash",
            "gemini-2.0-flash-exp",
            "deepseek-reasoner",
            "deepseek-chat",
            "qwen-plus",
            "qwen-turbo",
            "kimi-k2",
            "kimi-k2-thinking",
            "glm-4.7",
            "glm-4-flash",
            "minimax-m2.5",
            "claude-opus-4-5",
            "gemini-2.5-pro",
            "grok-3",
            "qwen-max",
        ],
    );
    e.aliases = vec!["bm".into()];
    v.push(e);
    let mut e = entry(
        "byteplus",
        Format::OpenAI,
        "https://ark.ap-southeast.bytepluses.com/api/v3/chat/completions",
        AuthHeader::Bearer,
        &["seed-2.0", "kimi-k2-thinking", "glm-4.7", "gpt-oss-120b"],
    );
    e.aliases = vec!["bpm".into()];
    v.push(e);
    v.push(entry(
        "bytez",
        Format::OpenAI,
        "https://api.bytez.com/models/v2/openai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "cerebras",
        Format::OpenAI,
        "https://api.cerebras.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["gpt-oss-120b", "gemma-4-31b", "zai-glm-4.7"],
    ));
    v.push(entry(
        "charm-hyper",
        Format::OpenAI,
        "https://hyper.charm.land/v1/chat/completions",
        AuthHeader::Bearer,
        &["hyper/auto"],
    ));
    v.push(entry(
        "chenzk",
        Format::OpenAI,
        "https://chenzk.top/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "chutes",
        Format::OpenAI,
        "https://llm.chutes.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["Qwen2.5-72B-Instruct"],
    ));
    v.push(entry(
        "codestral",
        Format::OpenAI,
        "https://codestral.mistral.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "cohere",
        Format::OpenAI,
        "https://api.cohere.com/compatibility/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "command-a-reasoning-08-2025",
            "command-a-vision-07-2025",
            "command-a-03-2025",
            "command-r7b-12-2024",
            "command-r-plus-08-2024",
            "command-r-08-2024",
        ],
    ));
    v.push(entry(
        "coze",
        Format::OpenAI,
        "https://api.coze.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["claude-3-7-sonnet-20250514"],
    ));
    v.push(entry(
        "crof",
        Format::OpenAI,
        "https://crof.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "deepseek-v4-flash-0731",
            "deepseek-v3.2",
            "kimi-k2.6",
            "kimi-k2.7-code",
            "kimi-k3",
            "kimi-k3-eco",
            "glm-5.1",
            "glm-5.2",
            "mimo-v2.5-pro",
            "gemma-4-31b-it",
            "qwen3.6-27b",
            "qwen3.5-397b-a17b",
            "qwen3.5-9b",
        ],
    ));
    v.push(entry(
        "dahl",
        Format::OpenAI,
        "https://inference.dahl.global/v1/chat/completions",
        AuthHeader::Bearer,
        &["MiniMaxAI/MiniMax-M2.7", "moonshotai/Kimi-K2.6"],
    ));
    let mut e = entry(
        "databricks",
        Format::OpenAI,
        "https://adb-0000000000000000.0.azuredatabricks.net/serving-endpoints",
        AuthHeader::Bearer,
        &[],
    );
    e.requires_base_url = true;
    v.push(e);
    v.push(entry(
        "deepinfra",
        Format::OpenAI,
        "https://api.deepinfra.com/v1/openai/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "dgrid",
        Format::OpenAI,
        "https://api.dgrid.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["dgridai/free"],
    ));
    v.push(entry(
        "dify",
        Format::OpenAI,
        "https://api.dify.ai",
        AuthHeader::Bearer,
        &["auto"],
    ));
    let mut e = entry(
        "dit",
        Format::OpenAI,
        "https://api.dit.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["gpt-5.4", "claude-sonnet-4-6"],
    );
    e.aliases = vec!["dai".into()];
    v.push(e);
    v.push(entry(
        "factory",
        Format::OpenAI,
        "https://api.factory.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["auto"],
    ));
    let mut e = entry(
        "featherless-ai",
        Format::OpenAI,
        "https://api.featherless.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["featherless".into()];
    v.push(e);
    let mut e = entry(
        "freeaiapikey",
        Format::OpenAI,
        "https://api.freeaiapikey.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "openai/gpt-4o",
            "openai/gpt-5.4",
            "openai/gpt-5.5",
            "openai/gpt-5.6-sol",
            "anthropic/claude-opus-4.6",
            "anthropic/claude-opus-4.7",
            "anthropic/claude-opus-4.8",
            "anthropic/claude-opus-5",
            "anthropic/claude-sonnet-4.6",
            "anthropic/claude-sonnet-5",
        ],
    );
    e.aliases = vec!["faik".into()];
    v.push(e);
    let mut e = entry(
        "freemodel-dev",
        Format::OpenAI,
        "https://api.freemodel.dev/v1/chat/completions",
        AuthHeader::Bearer,
        &["gpt-5.5", "gpt-5.4", "gpt-5.4-mini", "gpt-5.3-codex"],
    );
    e.aliases = vec!["fmd".into()];
    v.push(e);
    let mut e = entry(
        "freetheai",
        Format::OpenAI,
        "https://api.freetheai.xyz/v1/chat/completions",
        AuthHeader::Bearer,
        &["gpt-4o-mini", "llama-3.3-70b-instruct", "deepseek-chat"],
    );
    e.aliases = vec!["fta".into()];
    v.push(e);
    let mut e = entry(
        "friendliai",
        Format::OpenAI,
        "https://api.friendli.ai/serverless/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["friendli".into()];
    v.push(e);
    let mut e = entry(
        "g4f-gemini",
        Format::OpenAI,
        "https://g4f.space/api/gemini/v1/chat/completions",
        AuthHeader::Bearer,
        &["models/gemini-2.5-flash", "models/gemini-2.5-pro"],
    );
    e.aliases = vec!["g4fgem".into()];
    v.push(e);
    let mut e = entry(
        "g4f-groq",
        Format::OpenAI,
        "https://g4f.space/api/groq/v1/chat/completions",
        AuthHeader::Bearer,
        // Groq retired both former seeds (see the groq entry); what
        // this mirror serves now is unknown, so seed nothing and let
        // probe/model-sync ask the upstream instead of guessing.
        &[],
    );
    e.aliases = vec!["g4fgroq".into()];
    v.push(e);
    let mut e = entry(
        "g4f-nvidia",
        Format::OpenAI,
        "https://g4f.space/api/nvidia/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "nvidia/nemotron-3-nano-30b-a3b",
            "z-ai/glm-5.2",
            "minimaxai/minimax-m2.7",
        ],
    );
    e.aliases = vec!["g4fnv".into()];
    v.push(e);
    let mut e = entry(
        "g4f-ollama",
        Format::OpenAI,
        "https://g4f.space/api/ollama/v1/chat/completions",
        AuthHeader::Bearer,
        &["gemma3:4b"],
    );
    e.aliases = vec!["g4foll".into()];
    v.push(e);
    let mut e = entry(
        "g4f-pollinations",
        Format::OpenAI,
        "https://g4f.space/api/pollinations/v1/chat/completions",
        AuthHeader::Bearer,
        &["openai", "openai-fast"],
    );
    e.aliases = vec!["g4fpol".into()];
    v.push(e);
    v.push(entry(
        "galadriel",
        Format::OpenAI,
        "https://api.galadriel.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "gigachat",
        Format::OpenAI,
        "https://gigachat.devices.sberbank.ru/api/v1",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "gitlawb",
        Format::OpenAI,
        "https://opengateway.gitlawb.com/v1/xiaomi-mimo",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["glb".into()];
    v.push(e);
    let mut e = entry(
        "gitlawb-gmi",
        Format::OpenAI,
        "https://opengateway.gitlawb.com/v1/gmi-cloud",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["glb-gmi".into()];
    v.push(e);
    v.push(entry(
        "heroku",
        Format::OpenAI,
        "https://us.inference.heroku.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "huggingface",
        Format::OpenAI,
        "https://router.huggingface.co/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "meta-llama/llama-3.1-8b-instruct",
            "meta-llama/llama-3.2-11b-instruct",
            "mistralai/mistral-7b-instruct",
            "google/gemma-2-9b-it",
            "Qwen/Qwen2.5-7B-Instruct",
            "deepseek-ai/DeepSeek-V3",
        ],
    );
    e.aliases = vec!["hf".into()];
    v.push(e);
    let mut e = entry(
        "hyperbolic",
        Format::OpenAI,
        "https://api.hyperbolic.xyz/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "Qwen/QwQ-32B",
            "deepseek-ai/DeepSeek-R1",
            "deepseek-ai/DeepSeek-V3",
            "meta-llama/Llama-3.3-70B-Instruct",
            "meta-llama/Llama-3.2-3B-Instruct",
            "Qwen/Qwen2.5-72B-Instruct",
            "Qwen/Qwen2.5-Coder-32B-Instruct",
            "NousResearch/Hermes-3-Llama-3.1-70B",
        ],
    );
    e.aliases = vec!["hyp".into()];
    v.push(e);
    v.push(entry(
        "iflytek",
        Format::OpenAI,
        "https://spark-api-open.xf-yun.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "4.0Ultra",
            "generalv3.5",
            "max-32k",
            "generalv3",
            "pro-128k",
            "lite",
        ],
    ));
    v.push(entry(
        "inception",
        Format::OpenAI,
        "https://api.inceptionlabs.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["mercury-2"],
    ));
    let mut e = entry(
        "inference-net",
        Format::OpenAI,
        "https://api.inference.net/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["inet".into()];
    v.push(e);
    v.push(entry(
        "internlm",
        Format::OpenAI,
        "https://chat.intern-ai.org.cn/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "intern-s1-pro",
            "intern-s1",
            "intern-s1-mini",
            "internvl3.5-latest",
            "intern-latest",
        ],
    ));
    v.push(entry(
        "kenari",
        Format::OpenAI,
        "https://kenari.id/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "kie",
        Format::OpenAI,
        "https://api.kie.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "claude-fable-5",
            "claude-opus-5",
            "claude-sonnet-5",
            "claude-haiku-4-5",
            "gpt-5-6-sol",
            "gpt-5-6-terra",
            "gpt-5-6-luna",
            "gemini-3-1-pro",
            "gemini-3-7-flash",
            "grok-4-6",
        ],
    ));
    let mut e = entry(
        "kilo-gateway",
        Format::OpenAI,
        "https://api.kilo.ai/api/gateway/chat/completions",
        AuthHeader::Bearer,
        &[
            "kilo-auto/free",
            "kilo-auto/frontier",
            "kilo-auto/balanced",
            "minimax/minimax-m2.5:free",
            "arcee-ai/trinity-large-preview:free",
        ],
    );
    e.aliases = vec!["kg".into()];
    v.push(e);
    let mut e = entry(
        "lambda-ai",
        Format::OpenAI,
        "https://api.lambda.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["lambda".into()];
    v.push(e);
    let mut e = entry(
        "leonardo",
        Format::OpenAI,
        "https://cloud.leonardo.ai/api/rest/v1",
        AuthHeader::Bearer,
        &["phoenix", "sdxl"],
    );
    e.aliases = vec!["leo".into()];
    v.push(e);
    v.push(entry(
        "liquid",
        Format::OpenAI,
        "https://inference.liquid.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["liquid-lfm-40b"],
    ));
    v.push(entry(
        "llamagate",
        Format::OpenAI,
        "https://llamagate.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "llm7",
        Format::OpenAI,
        "https://api.llm7.io/v1/chat/completions",
        AuthHeader::Bearer,
        // The dated ids this used to seed are all discontinued in the
        // free-catalog baseline; gpt-oss:20b is its active llm7 model.
        &["gpt-oss:20b"],
    ));
    let mut e = entry(
        "longcat",
        Format::OpenAI,
        "https://api.longcat.chat/openai/v1/chat/completions",
        AuthHeader::Bearer,
        &["LongCat-2.0"],
    );
    e.aliases = vec!["lc".into()];
    v.push(e);
    let mut e = entry(
        "meta-llama",
        Format::OpenAI,
        "https://api.llama.com/compat/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["meta".into()];
    v.push(e);
    v.push(entry(
        "minimax-cn",
        Format::OpenAI,
        "https://api.minimaxi.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "MiniMax-M3",
            "MiniMax-M2.7",
            "MiniMax-M2.7-highspeed",
            "MiniMax-M2.5",
            "MiniMax-M2.5-highspeed",
        ],
    ));
    v.push(entry(
        "modal",
        Format::OpenAI,
        "https://api.modal.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["google/gemini-2.0-flash"],
    ));
    let mut e = entry(
        "modelscope",
        Format::OpenAI,
        "https://api-inference.modelscope.cn/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["ms".into()];
    v.push(e);
    let mut e = entry(
        "monsterapi",
        Format::OpenAI,
        "https://api.monsterapi.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "meta-llama/Meta-Llama-3.1-8B-Instruct",
            "meta-llama/Llama-3.3-70B-Instruct",
        ],
    );
    e.aliases = vec!["monster".into()];
    v.push(e);
    v.push(entry(
        "morph",
        Format::OpenAI,
        "https://api.morphllm.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "naga-ac",
        Format::OpenAI,
        "https://api.naga.ac/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["naga".into()];
    v.push(e);
    v.push(entry(
        "nanogpt",
        Format::OpenAI,
        "https://nano-gpt.com/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "nlpcloud",
        Format::OpenAI,
        "https://api.nlpcloud.io/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "chatdolphin",
            "dolphin",
            "finetuned-llama-3-70b",
            "llama-3-1-405b",
            "llama-3-8b-instruct",
        ],
    );
    e.aliases = vec!["nlpc".into()];
    v.push(e);
    let mut e = entry(
        "nous-research",
        Format::OpenAI,
        "https://inference-api.nousresearch.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["Hermes-4-405B", "Hermes-4-70B"],
    );
    e.aliases = vec!["nous".into()];
    v.push(e);
    v.push(entry(
        "novita",
        Format::OpenAI,
        "https://api.novita.ai/openai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "deepseek/deepseek-v4-pro",
            "deepseek/deepseek-v4-flash",
            "deepseek/deepseek-v3.2",
            "moonshotai/kimi-k3",
            "moonshotai/kimi-k2.7-code",
            "moonshotai/kimi-k2.6",
            "zai-org/glm-5.2",
            "zai-org/glm-5.1",
            "zai-org/glm-4.7",
            "minimax/minimax-m3",
            "minimax/minimax-m2.7",
            "qwen/qwen3.7-max",
            "qwen/qwen3.6-plus",
            "qwen/qwen3.5-397b-a17b",
            "qwen/qwen3-coder-480b-a35b-instruct",
            "xiaomimimo/mimo-v2.5-pro",
            "google/gemma-4-31b-it",
            "meta-llama/llama-3.1-8b-instruct",
        ],
    ));
    v.push(entry(
        "nscale",
        Format::OpenAI,
        "https://inference.api.nscale.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "nube",
        Format::OpenAI,
        "https://ai.nube.sh/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "nvidia",
        Format::OpenAI,
        "https://integrate.api.nvidia.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "moonshotai/kimi-k3",
            "deepseek-ai/deepseek-v4-pro-0813",
            "deepseek-ai/deepseek-v4-flash-0731",
            "meta/muse-glimmer-30b",
            "poolside/laguna-xs-2.1",
            "google/gemma-4-31b-it",
            "google/diffusiongemma-26b-a4b-it",
            "nvidia/nemotron-3-ultra-550b-a55b",
            "nvidia/nemotron-3-super-120b-a12b",
            "nvidia/nemotron-3.5-lightning-30b-a3b",
            "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
            "openai/gpt-oss-120b",
        ],
    ));
    let mut e = entry(
        "openadapter",
        Format::OpenAI,
        "https://api.openadapter.in/v1/chat/completions",
        AuthHeader::Bearer,
        &["glm-4.7"],
    );
    e.aliases = vec!["oad".into()];
    v.push(e);
    v.push(entry(
        "orcarouter",
        Format::OpenAI,
        "https://api.orcarouter.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "orcarouter/auto",
            "openai/gpt-5.5",
            "google/gemini-3.6-flash",
            "anthropic/claude-opus-4.8",
            "grok/grok-4.3",
            "deepseek/deepseek-v4-pro",
            "minimax/minimax-m2.7",
            "qwen/qwen3.7-max",
        ],
    ));
    let mut e = entry(
        "ovhcloud",
        Format::OpenAI,
        "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["ovh".into()];
    v.push(e);
    let mut e = entry(
        "perplexity-agent",
        Format::OpenAIResponses,
        "https://api.perplexity.ai/v1/responses",
        AuthHeader::Bearer,
        &["openai/gpt-5.6-sol", "perplexity/kimi-k3"],
    );
    e.aliases = vec!["pplx-agent".into()];
    v.push(e);
    let mut e = entry(
        "pioneer",
        Format::OpenAI,
        "https://api.pioneer.ai/v1/chat/completions",
        AuthHeader::XApiKey,
        &[
            "Qwen/Qwen3-32B",
            "Qwen/Qwen3.6-27B",
            "Qwen/Qwen3.5-9B",
            "Qwen/Qwen3-8B",
            "Qwen/Qwen3-4B-Base",
            "Qwen/Qwen3-1.7B-Base",
            "meta-llama/Llama-3.1-8B-Instruct",
            "meta-llama/Llama-3.2-1B-Instruct",
            "google/gemma-3-4b-pt",
            "HuggingFaceTB/SmolLM3-3B-Base",
        ],
    );
    e.aliases = vec!["pn".into()];
    v.push(e);
    v.push(entry(
        "plamo",
        Format::OpenAI,
        "https://api.platform.preferredai.jp/v1/chat/completions",
        AuthHeader::Bearer,
        &["plamo-3.0-prime"],
    ));
    v.push(entry(
        "predibase",
        Format::OpenAI,
        "https://serving.app.predibase.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "publicai",
        Format::OpenAI,
        "https://api.publicai.co/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "qianfan",
        Format::OpenAI,
        "https://qianfan.baidubce.com/v2/chat/completions",
        AuthHeader::Bearer,
        &["ernie-5.1", "ernie-5.0-thinking-latest", "ernie-x1.1"],
    ));
    v.push(entry(
        "qiniu",
        Format::OpenAI,
        "https://api.qnaigc.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "qwen-cloud",
        Format::OpenAI,
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["qwc".into()];
    v.push(e);
    let mut e = entry(
        "qwen-cloud-token-plan",
        Format::OpenAI,
        "https://token-plan.maas.qianwenaiapi.com/compatible-mode/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "qwen3.8-max",
            "qwen3.7-max",
            "qwen3.7-plus",
            "qwen3.6-flash",
            "glm-5.2",
            "deepseek-v4-pro",
            "deepseek-v4-flash-0731",
        ],
    );
    e.aliases = vec!["qct".into()];
    v.push(e);
    v.push(entry(
        "regolo",
        Format::OpenAI,
        "https://api.regolo.ai",
        AuthHeader::Bearer,
        &["regolo-chat", "regolo-fast"],
    ));
    v.push(entry(
        "reka",
        Format::OpenAI,
        "https://api.reka.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["reka-flash-3", "reka-flash", "reka-edge-2603"],
    ));
    let mut e = entry(
        "sambanova",
        Format::OpenAI,
        "https://api.sambanova.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["samba".into()];
    v.push(e);
    v.push(entry(
        "sarvam",
        Format::OpenAI,
        "https://api.sarvam.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["sarvam-105b", "sarvam-30b"],
    ));
    let mut e = entry(
        "scaleway",
        Format::OpenAI,
        "https://api.scaleway.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "qwen3-235b-a22b-instruct-2507",
            "llama-3.1-70b-instruct",
            "llama-3.1-8b-instruct",
            "mistral-small-3.2-24b-instruct-2506",
            "deepseek-v3-0324",
            "gpt-oss-120b",
        ],
    );
    e.aliases = vec!["scw".into()];
    v.push(e);
    v.push(entry(
        "sensenova",
        Format::OpenAI,
        "https://token.sensenova.cn/v1/chat/completions",
        AuthHeader::Bearer,
        &["sensenova-6.7-flash-lite", "deepseek-v4-flash", "glm-5.2"],
    ));
    let mut e = entry(
        "snowflake",
        Format::OpenAI,
        "https://{account}.snowflakecomputing.com/api/v2",
        AuthHeader::Bearer,
        &[],
    );
    e.requires_base_url = true;
    v.push(e);
    v.push(entry(
        "sparkdesk",
        Format::OpenAI,
        "https://spark-api-open.xf-yun.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["4.0Ultra", "generalv3", "pro-128k", "lite"],
    ));
    v.push(entry(
        "stepfun",
        Format::OpenAI,
        "https://api.stepfun.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "step-3.7-flash",
            "step-3.5-flash",
            "step-3.5-flash-2603",
            "step-1o-turbo-vision",
            "step-1v",
        ],
    ));
    v.push(entry(
        "sumopod",
        Format::OpenAI,
        "https://ai.sumopod.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "synthetic",
        Format::OpenAI,
        "https://api.synthetic.new/openai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "hf:openai/gpt-oss-120b",
            "hf:zai-org/GLM-5.2",
            "hf:moonshotai/Kimi-K2.7-Code",
            "hf:Qwen/Qwen3.6-27B",
            "hf:MiniMaxAI/MiniMax-M3",
            "hf:zai-org/GLM-4.7-Flash",
            "hf:nvidia/NVIDIA-Nemotron-3-Super-120B-A12B-NVFP4",
        ],
    ));
    let mut e = entry(
        "tabitoken",
        Format::Claude,
        "https://tabitoken.com/v1/messages",
        AuthHeader::XApiKey,
        &[
            "claude-opus-5",
            "claude-opus-5-thinking",
            "claude-opus-4-8",
            "claude-opus-4-8-thinking",
        ],
    );
    e.extra_headers
        .push(("anthropic-version".into(), "2023-06-01".into()));
    e.chat_path = Some("".into());
    v.push(e);
    v.push(entry(
        "tencent",
        Format::OpenAI,
        "https://api.hunyuan.cloud.tencent.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "hunyuan-turbos-latest",
            "hunyuan-t1-latest",
            "hunyuan-pro",
            "hunyuan-vision",
            "hunyuan-functioncall",
            "hunyuan-lite",
        ],
    ));
    let mut e = entry(
        "token-kiosk",
        Format::OpenAI,
        "https://agent-router.gaib.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "claude-3-5-sonnet",
            "deepseek-v3",
            "deepseek-r1",
            "kimi-k1.5",
            "minimax-m6",
        ],
    );
    e.aliases = vec!["tk".into()];
    v.push(e);
    let mut e = entry(
        "tokenrouter",
        Format::OpenAI,
        "https://api.tokenrouter.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["minimax-3", "deepseek-v4-pro", "deepseek-v4-flash"],
    );
    e.aliases = vec!["trk".into()];
    v.push(e);
    v.push(entry(
        "typhoon",
        Format::OpenAI,
        "https://api.opentyphoon.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &["typhoon-v2.5-30b-a3b-instruct"],
    ));
    let mut e = entry(
        "uc-direct",
        Format::OpenAI,
        "https://api.uncensored.com/api/v1",
        AuthHeader::XApiKey,
        &[
            "claude-opus-5",
            "claude-opus-5-fast",
            "claude-fable-5",
            "claude-opus-4.8",
            "claude-opus-4.5",
            "claude-sonnet-4.5",
            "claude-haiku-4.5",
            "claude-opus-4.7",
            "claude-opus-4.6",
            "claude-sonnet-4.6",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
            "gpt-4o",
            "gpt-4o-mini",
            "gpt-5.2",
            "gpt-5.2-codex",
            "gpt-5.3-codex",
            "gpt-5.4",
            "gpt-5.4-mini",
            "gpt-5.4-pro",
            "gpt-5.4-nano",
            "gpt-5.5",
            "gpt-5.5-pro",
            "gpt-5-mini",
            "gpt-5-nano",
            "openai-gpt-oss-120b",
            "gemini-3-6-flash",
            "gemini-3-flash-preview",
            "gemini-3.1-pro-preview",
            "gemini-3.1-flash-lite",
            "gemini-2.5-pro",
            "gemini-2.5-flash",
            "gemma-3-27b-it",
            "grok-4-6",
            "grok-4.5",
            "grok-4.20-beta",
            "grok-4.3",
            "deepseek-v4-flash-0731",
            "deepseek-v3.2",
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "deepseek-r1",
            "qwen-3-8-2-4t-a95b",
            "qwen-3-8-max",
            "qwen-3-6-35b-a3b",
            "qwen3-235b-a22b-2507",
            "qwen3-235b-a22b-thinking-2507",
            "qwen3.5-397b-a17b",
            "qwen3.6-27b",
            "qwen3-30b-a3b",
            "qwen3-5-35b-a3b",
            "qwen3-5-9b",
            "qwen3-coder",
            "qwen3-next-80b-a3b-instruct",
            "qwen3-vl-235b-a22b-thinking",
            "qwen3-vl-30b-a3b-thinking",
            "qwen3.5-flash",
            "qwen3.5-plus",
            "kimi-k3",
            "kimi-k2",
            "kimi-k2.5",
            "kimi-k2.6",
            "kimi-k2-thinking",
            "glm-5.2",
            "glm-4.7-flash",
            "glm-5",
            "glm-5.1",
            "glm-4.7",
            "glm-4.6",
            "minimax-m2.1",
            "minimax-m2.5",
            "minimax-m2.7",
            "mistral-large",
            "mistral-small-3.2-24b-instruct",
            "llama-3.2-3b-instruct",
            "llama-3.3-70b-instruct",
            "nvidia-nemotron-3-5-lightning-30b-a3b",
            "nvidia-nemotron-3-nano-30b-a3b",
            "hermes-3-llama-3.1-405b",
        ],
    );
    e.aliases = vec!["ucd".into()];
    v.push(e);
    let mut e = entry(
        "uncloseai",
        Format::OpenAI,
        "https://hermes.ai.unturf.com/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "adamo1139/Hermes-3-Llama-3.1-8B-FP8-Dynamic",
            "qwen3.6:27b",
            "gemma4:31b",
        ],
    );
    e.aliases = vec!["unc".into()];
    v.push(e);
    v.push(entry(
        "upstage",
        Format::OpenAI,
        "https://api.upstage.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "v0-vercel",
        Format::OpenAI,
        "https://api.v0.dev/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["v0".into()];
    v.push(e);
    v.push(entry(
        "venice",
        Format::OpenAI,
        "https://api.venice.ai/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "vercel-ai-gateway",
        Format::OpenAI,
        "https://ai-gateway.vercel.sh/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["vag".into()];
    v.push(e);
    v.push(entry(
        "volcengine",
        Format::OpenAI,
        "https://ark.cn-beijing.volces.com/api/v3/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "volcengine-agent-plan",
        Format::OpenAI,
        "https://ark.cn-beijing.volces.com/api/plan/v3/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["veap".into()];
    v.push(e);
    let mut e = entry(
        "volcengine-coding-plan",
        Format::OpenAI,
        "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["vecp".into()];
    v.push(e);
    let mut e = entry(
        "wafer",
        Format::Claude,
        "https://pass.wafer.ai/v1/messages",
        AuthHeader::Bearer,
        &[
            "DeepSeek-V4-Pro",
            "MiniMax-M2.7",
            "Qwen3.5-397B-A17B",
            "GLM-5.1",
        ],
    );
    e.extra_headers
        .push(("anthropic-version".into(), "2023-06-01".into()));
    e.chat_path = Some("".into());
    v.push(e);
    v.push(entry(
        "wandb",
        Format::OpenAI,
        "https://api.inference.wandb.ai/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    v.push(entry(
        "writer",
        Format::OpenAI,
        "https://api.writer.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["palmyra-x5", "palmyra-x4"],
    ));
    v.push(entry(
        "x5lab",
        Format::OpenAI,
        "https://api.x5lab.dev/v1/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    let mut e = entry(
        "xiaomi-mimo",
        Format::OpenAI,
        "https://api.xiaomimimo.com/v1",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["mimo".into()];
    v.push(e);
    let mut e = entry(
        "xiaomi-mimo-token-plan",
        Format::OpenAI,
        "https://token-plan-sgp.xiaomimimo.com/v1",
        AuthHeader::Bearer,
        &[],
    );
    e.aliases = vec!["mimotp".into()];
    v.push(e);
    v.push(entry(
        "yi",
        Format::OpenAI,
        "https://api.lingyiwanwu.com/v1/chat/completions",
        AuthHeader::Bearer,
        &["yi-large"],
    ));
    let mut e = entry(
        "zenmux",
        Format::OpenAI,
        "https://zenmux.ai/api/v1/chat/completions",
        AuthHeader::Bearer,
        &[
            "google/gemini-3.1-pro-preview",
            "google/gemini-3-flash-preview",
            "openai/gpt-5",
            "anthropic/claude-sonnet-4.5",
            "anthropic/claude-opus-4.5",
            "deepseek/deepseek-chat",
            "x-ai/grok-4.1-fast",
            "mistralai/mistral-large-2512",
            "z-ai/glm-4.6v-flash",
        ],
    );
    e.aliases = vec!["zm".into()];
    v.push(e);
    v.push(entry(
        "mistral",
        Format::OpenAI,
        "https://api.mistral.ai/v1",
        AuthHeader::Bearer,
        &[
            "mistral-large-latest",
            "mistral-small-latest",
            "codestral-latest",
        ],
    ));

    v.push(entry(
        "together",
        Format::OpenAI,
        "https://api.together.xyz/v1",
        AuthHeader::Bearer,
        &[],
    ));

    v.push(entry(
        "fireworks",
        Format::OpenAI,
        "https://api.fireworks.ai/inference/v1",
        AuthHeader::Bearer,
        &[],
    ));

    v.push(entry(
        "perplexity",
        Format::OpenAI,
        "https://api.perplexity.ai/chat/completions",
        AuthHeader::Bearer,
        &["sonar", "sonar-pro", "sonar-reasoning"],
    ));

    // Global MiniMax docs (platform.minimax.io, checked 2026-12-22):
    // OpenAI-compatible base is api.minimax.io/v1; the old
    // api.minimax.chat host and Text-01/M1 seeds are generations stale.
    // Explicit per-connection base URLs are untouched; only
    // default-base connections move to the documented host.
    v.push(entry(
        "minimax",
        Format::OpenAI,
        "https://api.minimax.io/v1",
        AuthHeader::Bearer,
        &["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"],
    ));

    // SiliconFlow runs separate CN (.cn) and global (.com) platforms;
    // keys belong to the issuing platform and are not interchangeable.
    // The existing id keeps the CN default (flipping it would break
    // stored CN-key connections); global keys get an explicit entry.
    v.push(entry(
        "siliconflow",
        Format::OpenAI,
        "https://api.siliconflow.cn/v1",
        AuthHeader::Bearer,
        &["Qwen/Qwen3.5-4B", "Qwen/Qwen3.5-9B"],
    ));
    v.push(entry(
        "siliconflow-global",
        Format::OpenAI,
        "https://api.siliconflow.com/v1",
        AuthHeader::Bearer,
        &["Qwen/Qwen3.5-4B", "Qwen/Qwen3.5-9B"],
    ));

    v.push(entry(
        "dashscope",
        Format::OpenAI,
        "https://dashscope.aliyuncs.com/compatible-mode/v1",
        AuthHeader::Bearer,
        &["qwen-max", "qwen-plus", "qwen-turbo"],
    ));
    v.last_mut().unwrap().aliases = vec!["qwen".into(), "aliyun".into()];

    v.push(entry(
        "doubao",
        Format::OpenAI,
        "https://ark.cn-beijing.volces.com/api/v3/chat/completions",
        AuthHeader::Bearer,
        &[],
    ));
    // No "volcengine" alias: it is a canonical provider of its own, so
    // the alias was dead (canonical wins) and only misled readers.
    v.last_mut().unwrap().aliases = vec!["ark".into()];

    // Search providers: no chat surface, one `search` model each so
    // `/v1/search` routing, allow-lists and the catalogue can name them
    // (`tavily/search`, …). The executor layer in `src/search.rs`
    // translates the normalized request per provider; the registry row
    // exists so env keys (`TAVILY_API_KEY`, …), connections and base
    // URLs resolve through the same paths as every other provider.
    // Brave's key header (`X-Subscription-Token`) is not representable
    // as an `AuthHeader`, so the search layer adds it; `None` keeps
    // generic passthrough from inventing a Bearer header for it.
    // Firecrawl/Jina/TinyFish also sell page fetch, but the gateway
    // surface here is search only, so they seed the same one model.
    let mut e = entry(
        "tavily",
        Format::OpenAI,
        "https://api.tavily.com",
        AuthHeader::Bearer,
        &["search"],
    );
    e.aliases = vec!["tavily-search".into()];
    v.push(e);
    let mut e = entry(
        "exa",
        Format::OpenAI,
        "https://api.exa.ai",
        AuthHeader::XApiKey,
        &["search"],
    );
    e.aliases = vec!["exa-search".into()];
    v.push(e);
    let mut e = entry(
        "brave",
        Format::OpenAI,
        "https://api.search.brave.com/res/v1",
        AuthHeader::None,
        &["search"],
    );
    e.aliases = vec!["brave-search".into()];
    v.push(e);
    let mut e = entry(
        "serper",
        Format::OpenAI,
        "https://google.serper.dev",
        AuthHeader::XApiKey,
        &["search"],
    );
    e.aliases = vec!["serper-search".into()];
    v.push(e);
    let mut e = entry(
        "firecrawl",
        Format::OpenAI,
        "https://api.firecrawl.dev",
        AuthHeader::Bearer,
        &["search"],
    );
    e.aliases = vec!["firecrawl-search".into()];
    v.push(e);
    let mut e = entry(
        "jina",
        Format::OpenAI,
        "https://s.jina.ai",
        AuthHeader::Bearer,
        &["search"],
    );
    e.aliases = vec!["jina-search".into()];
    v.push(e);
    let mut e = entry(
        "tinyfish",
        Format::OpenAI,
        "https://api.search.tinyfish.ai",
        AuthHeader::XApiKey,
        &["search"],
    );
    e.aliases = vec!["tinyfish-search".into(), "tinysearch".into()];
    v.push(e);

    // Local inference lanes are normal providers, listed like any
    // other; they only serve traffic once the operator adds a
    // connection, same as a cloud provider without a key.
    {
        let mut e = entry(
            "ollama",
            Format::OpenAI,
            "http://127.0.0.1:11434/v1",
            AuthHeader::None,
            &[],
        );
        e.is_local = true;
        e.auth_type = AuthType::Local;
        e.aliases = vec!["ollama-local".into()];
        v.push(e);

        let mut e = entry(
            "lmstudio",
            Format::OpenAI,
            "http://127.0.0.1:1234/v1",
            AuthHeader::None,
            &[],
        );
        e.is_local = true;
        e.auth_type = AuthType::Local;
        e.aliases = vec!["lm-studio".into()];
        v.push(e);

        // Local/self-hosted gateways with no sourced default port:
        // operator supplies the base URL upfront, never a guessed
        // target. Blank base is refused at connection write.
        for id in [
            "9router", "cliproxyapi", "vllm", "docker-model-runner",
            "llama-cpp", "mlx-gemma", "mlx-qwen", "lemonade",
            "llamafile", "oobabooga", "xinference", "triton",
        ] {
            let mut e = entry(id, Format::OpenAI, "", AuthHeader::Bearer, &[]);
            e.is_local = true;
            e.auth_type = AuthType::Local;
            e.requires_base_url = true;
            e.passthrough_models = true;
            v.push(e);
        }
    }

    // No static Authorization extra: the resolved key emits the single
    // Bearer header. A bare `Authorization: Bearer` extra duplicated it
    // with an empty token on every keyed request.
    let mut e = entry(
        "cloudflare-ai",
        Format::OpenAI,
        "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
        AuthHeader::Bearer,
        &["@cf/meta/llama-3.1-8b-instruct-fp8-fast", "@cf/meta/llama-3.3-70b-instruct-fp8-fast"],
    );
    e.aliases = vec!["cf".into(), "cloudflare".into(), "cloudflare-workers-ai".into(), "workers-ai".into()];
    e.passthrough_models = true;
    v.push(e);

    let e = entry(
        "ollama-cloud",
        Format::OpenAI,
        "https://ollama.com/v1",
        AuthHeader::Bearer,
        &["gpt-oss:120b", "qwen3-coder:480b", "deepseek-v3.1:671b"],
    );
    v.push(e);

    v
}

/// alias → canonical id table (parity: `PROVIDER_ID_TO_ALIAS`). Built once:
/// resolution is on the per-request path and rebuilding ~100 inserts per
/// lookup cost microseconds a request for a table that never changes.
pub fn provider_aliases() -> &'static HashMap<&'static str, &'static str> {
    static ALIASES: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    ALIASES.get_or_init(|| {
    let mut m = HashMap::new();
    m.insert("codex", "codex");
    m.insert("cx", "codex");
    m.insert("antigravity", "antigravity");
    m.insert("agy", "antigravity");
    m.insert("anthropic", "anthropic");
    m.insert("claude", "anthropic");
    m.insert("openai", "openai");
    m.insert("gpt", "openai");
    m.insert("chatgpt", "openai");
    m.insert("gemini", "gemini");
    m.insert("google", "gemini");
    m.insert("bard", "gemini");
    m.insert("glm", "glm");
    m.insert("zhipu", "glm");
    m.insert("bigmodel", "glm");
    m.insert("zai", "zai");
    m.insert("z.ai", "zai");
    m.insert("kimi", "kimi");
    m.insert("moonshot", "kimi");
    m.insert("deepseek", "deepseek");
    m.insert("openrouter", "openrouter");
    m.insert("groq", "groq");
    m.insert("xai", "xai");
    m.insert("grok", "xai");
    m.insert("mistral", "mistral");
    m.insert("together", "together");
    m.insert("fireworks", "fireworks");
    m.insert("perplexity", "perplexity");
    m.insert("perplexityai", "perplexity");
    m.insert("minimax", "minimax");
    m.insert("siliconflow", "siliconflow");
    m.insert("dashscope", "dashscope");
    m.insert("qwen", "dashscope");
    m.insert("aliyun", "dashscope");
    m.insert("tavily", "tavily");
    m.insert("tavily-search", "tavily");
    m.insert("exa", "exa");
    m.insert("exa-search", "exa");
    m.insert("brave", "brave");
    m.insert("brave-search", "brave");
    m.insert("serper", "serper");
    m.insert("serper-search", "serper");
    m.insert("firecrawl", "firecrawl");
    m.insert("firecrawl-search", "firecrawl");
    m.insert("jina", "jina");
    m.insert("jina-search", "jina");
    m.insert("tinyfish", "tinyfish");
    m.insert("tinyfish-search", "tinyfish");
    m.insert("tinysearch", "tinyfish");
    m.insert("doubao", "doubao");
    m.insert("ark", "doubao");
    m.insert("ollama", "ollama");
    m.insert("lmstudio", "lmstudio");
    m.insert("ollama-cloud", "ollama-cloud");
    // Aliases the dashboard catalog advertises for registered
    // providers; unresolvable advertised prefixes are a dead end.
    m.insert("nr", "9router");
    m.insert("cmd", "command-code");
    m.insert("dmr", "docker-model-runner");
    m.insert("llamacpp", "llama-cpp");
    m.insert("ollamacloud", "ollama-cloud");
    m.insert("cloudflare-ai", "cloudflare-ai");
    m.insert("cf", "cloudflare-ai");
    m.insert("cloudflare", "cloudflare-ai");
    m.insert("cloudflare-workers-ai", "cloudflare-ai");
    m.insert("workers-ai", "cloudflare-ai");
    // Bulk-extracted aliases (parity: per-entry `alias` in the original registry).
    m.insert("af", "api-airforce");
    m.insert("aiml", "aimlapi");
    m.insert("ali", "alibaba");
    m.insert("ali-cn", "alibaba-cn");
    m.insert("bb", "blackbox");
    m.insert("bcp", "bailian-coding-plan");
    m.insert("bm", "bluesminds");
    m.insert("bpm", "byteplus");
    m.insert("bzl", "bazaarlink");
    m.insert("dai", "dit");
    m.insert("faik", "freeaiapikey");
    m.insert("featherless", "featherless-ai");
    m.insert("fmd", "freemodel-dev");
    m.insert("friendli", "friendliai");
    m.insert("fta", "freetheai");
    m.insert("g4fgem", "g4f-gemini");
    m.insert("g4fgroq", "g4f-groq");
    m.insert("g4fnv", "g4f-nvidia");
    m.insert("g4foll", "g4f-ollama");
    m.insert("g4fpol", "g4f-pollinations");
    m.insert("glb", "gitlawb");
    m.insert("glb-gmi", "gitlawb-gmi");
    m.insert("hf", "huggingface");
    m.insert("hyp", "hyperbolic");
    m.insert("inet", "inference-net");
    m.insert("kg", "kilo-gateway");
    m.insert("lambda", "lambda-ai");
    m.insert("lc", "longcat");
    m.insert("leo", "leonardo");
    m.insert("ling", "ant-ling");
    m.insert("meta", "meta-llama");
    m.insert("mimo", "xiaomi-mimo");
    m.insert("mimotp", "xiaomi-mimo-token-plan");
    m.insert("monster", "monsterapi");
    m.insert("ms", "modelscope");
    m.insert("naga", "naga-ac");
    m.insert("nlpc", "nlpcloud");
    m.insert("nous", "nous-research");
    m.insert("oad", "openadapter");
    m.insert("ovh", "ovhcloud");
    m.insert("pn", "pioneer");
    m.insert("pplx-agent", "perplexity-agent");
    m.insert("qct", "qwen-cloud-token-plan");
    m.insert("qwc", "qwen-cloud");
    m.insert("samba", "sambanova");
    m.insert("scw", "scaleway");
    m.insert("tk", "token-kiosk");
    m.insert("trk", "tokenrouter");
    m.insert("ucd", "uc-direct");
    m.insert("unc", "uncloseai");
    m.insert("v0", "v0-vercel");
    m.insert("vag", "vercel-ai-gateway");
    m.insert("veap", "volcengine-agent-plan");
    m.insert("vecp", "volcengine-coding-plan");
    m.insert("zm", "zenmux");
    m
    })
}

/// Operator-facing example base URL for a provider whose registry
/// base is a placeholder or operator-supplied. Cloud account
/// providers must not be told they "run on your machine".
pub fn example_base_url(provider: &str) -> &'static str {
    match provider {
        "snowflake" => "https://<your-account>.snowflakecomputing.com/api/v2",
        "databricks" => "https://<your-workspace>.cloud.databricks.com/serving-endpoints",
        "cloudflare-ai" => {
            "https://api.cloudflare.com/client/v4/accounts/<account-id>/ai/v1 (or set the connection account id)"
        }
        _ => "http://127.0.0.1:PORT/v1",
    }
}

/// Resolve a provider token (id or alias) to canonical id.
/// Canonical ids win over the alias table (an alias must never shadow a
/// real provider id), then the hand table, then each entry's own aliases,
/// so every canonical id and declared alias routes even when the hand
/// table forgot it (perplexity-agent, uc-direct, ollama-local, ...).
pub fn resolve_provider_alias(token: &str) -> Option<&'static str> {
    static RESOLVED: std::sync::OnceLock<HashMap<&'static str, &'static str>> =
        std::sync::OnceLock::new();
    let map = RESOLVED.get_or_init(|| {
        let mut m: HashMap<&'static str, &'static str> = HashMap::new();
        // Entry aliases first (weakest), hand table over them, canonical
        // ids last so they can never be shadowed.
        for e in static_registry() {
            let id: &'static str = Box::leak(e.id.clone().into_boxed_str());
            for alias in &e.aliases {
                let alias: &'static str = Box::leak(alias.clone().into_boxed_str());
                m.entry(alias).or_insert(id);
            }
        }
        for (alias, canon) in provider_aliases() {
            m.insert(alias, canon);
        }
        for e in static_registry() {
            let id: &'static str = Box::leak(e.id.clone().into_boxed_str());
            m.insert(id, id);
        }
        m
    });
    map.get(token).copied()
}

/// Per-connection flags a dynamic compatible entry has to remember.
/// Default is the upstream default: nothing opted in.
#[derive(Debug, Clone, Copy, Default)]
pub struct DynamicFlags {
    pub requires_plain_string_content: bool,
    /// Explicit custom-provider protocol for short-slug ids; `None`
    /// falls back to the kind a legacy family id encodes.
    pub custom_kind: Option<CustomProviderKind>,
}

/// The live registry: static entries + dynamic compatible families built from
/// credentials (`openai-compatible-<name>`, `anthropic-compatible-<name>`,
/// `anthropic-compatible-cc-<name>`).
#[derive(Default)]
pub struct Registry {
    entries: std::sync::RwLock<HashMap<String, Arc<RegistryEntry>>>,
}

impl Clone for Registry {
    fn clone(&self) -> Self {
        let snap = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        Self {
            entries: std::sync::RwLock::new(snap),
        }
    }
}

impl Registry {
    pub fn new(statics: &[Arc<RegistryEntry>]) -> Self {
        let mut entries = HashMap::with_capacity(statics.len());
        for e in statics {
            entries.insert(e.id.clone(), Arc::clone(e));
        }
        Self {
            entries: std::sync::RwLock::new(entries),
        }
    }

    /// Register a dynamic compatible provider from credentials.
    pub fn register_dynamic(
        &self,
        id: &str,
        base_url: Option<String>,
        api_type: Option<String>,
        chat_path: Option<String>,
        models: Vec<String>,
    ) {
        self.register_dynamic_with(
            id,
            base_url,
            api_type,
            chat_path,
            models,
            DynamicFlags::default(),
        );
    }

    /// Same as [`Registry::register_dynamic`] but carries per-connection flags
    /// the registry entry has to remember (today only
    /// `requiresPlainStringContent`). The 5-arg form delegates here so every
    /// existing call site keeps compiling and keeps the `false` default.
    pub fn register_dynamic_with(
        &self,
        id: &str,
        base_url: Option<String>,
        api_type: Option<String>,
        chat_path: Option<String>,
        models: Vec<String>,
        flags: DynamicFlags,
    ) {
        // The circuit store namespaces per-model bans and cooldowns as
        // `ban:provider|model` / `cool:provider|model`. A provider id that
        // itself carries those characters would let a connection name alias
        // another provider's ban key. There is no injection path today (ids
        // arrive only from the registry or a `*-compatible-*` prefix), but the
        // cost of refusing is one comparison, and the cost of not refusing is
        // a silent cross-provider state leak.
        if id.contains('|') || id.starts_with("ban:") || id.starts_with("cool:") {
            tracing::warn!(provider = %id, "rejecting provider id: reserved circuit-store characters");
            return;
        }

        // A dynamic (custom) registration must never overwrite a
        // built-in provider or shadow one of its aliases: with an
        // explicit custom_kind, any short slug reaches the insert
        // below, so `provider: "openai"` + `custom_kind: "openai"` +
        // an attacker base URL would silently replace the real
        // OpenAI entry (base, auth header, format) for every later
        // request, and `provider: "claude"` would shadow Anthropic
        // the same way through the alias. Canonical ids resolve to
        // themselves and aliases to their canonical id, so one
        // lookup covers both; judge the trimmed, lowercased slug so
        // case/whitespace spellings cannot slip past. The admin
        // write gate already refuses these slugs for new customs —
        // this is the choke point every path (boot re-registration
        // of a hand-edited store included) actually funnels through.
        if resolve_provider_alias(&id.trim().to_ascii_lowercase()).is_some() {
            tracing::warn!(provider = %id, "rejecting dynamic provider id: collides with a built-in provider or alias");
            return;
        }

        let kind = flags.custom_kind.or_else(|| legacy_custom_kind(id));
        let (format, _default_base, is_cc) = match kind {
            Some(CustomProviderKind::ClaudeCode) => {
                (Format::Claude, "https://api.anthropic.com/v1", true)
            }
            Some(CustomProviderKind::Anthropic) => {
                (Format::Claude, "https://api.anthropic.com/v1", false)
            }
            Some(CustomProviderKind::OpenAi) => {
                (Format::OpenAI, "https://api.openai.com/v1", false)
            }
            Some(CustomProviderKind::Gemini) => (
                Format::Gemini,
                "https://generativelanguage.googleapis.com/v1beta",
                false,
            ),
            Some(CustomProviderKind::Responses) => {
                (Format::OpenAIResponses, "https://api.openai.com/v1", false)
            }
            // A plain slug with no declared kind is not a custom
            // endpoint; refusing keeps a typo'd catalogue id from
            // shadowing the real entry.
            None => return,
        };
        let stored_api_type = api_type
            .as_deref()
            .map(StoredCompatApiType::from_raw)
            .unwrap_or(StoredCompatApiType::None);
        // Only the OpenAI-compatible family speaks the apiType matrix;
        // anthropic-compatible ids always stay on the single /messages path.
        let resolved_api_type = if format == Format::OpenAI {
            get_openai_compatible_type(id, stored_api_type)
        } else {
            StoredCompatApiType::None
        };
        let format =
            if format == Format::OpenAI && resolved_api_type == StoredCompatApiType::Responses {
                Format::OpenAIResponses
            } else {
                format
            };
        // `requireCompatibleBaseUrl` parity (#13452): a compatible connection
        // with no `baseUrl` must not inherit the public OpenAI/Anthropic
        // default (that would ship its stored key to a third party). Register
        // it with an empty base; the executor guard turns such requests into
        // an operator-facing error instead of a key leak. Statically
        // registered non-compatible providers keep their public default.
        let base = match base_url.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            Some(b) => b.to_string(),
            None => String::new(),
        };
        let mut e = RegistryEntry {
            id: id.to_string(),
            aliases: vec![],
            format,
            base_url: base.clone(),
            auth_header: match format {
                Format::Claude => AuthHeader::XApiKey,
                Format::Gemini => AuthHeader::XGoogApiKey,
                _ => AuthHeader::Bearer,
            },
            auth_type: AuthType::ApiKey,
            is_local: !base.is_empty() && is_local_hostname(&base),
            force_stream: false,
            url_suffix: "",
            extra_headers: Vec::new(),
            default_models: models,
            chat_path: sanitize_path(chat_path.as_deref().unwrap_or("")),
            is_cc,
            passthrough_models: false,
            compatible_api_type: resolved_api_type,
            is_compatible: true,
            requires_plain_string_content: flags.requires_plain_string_content,
            requires_base_url: false,
        };
        if is_cc {
            // The Claude-Code-compatible family keeps its own default path and
            // beta suffix; a stored custom chatPath still wins when present.
            if e.chat_path.is_none() {
                e.chat_path = Some("/chat_completion".to_string());
            }
            e.url_suffix = "?beta=true";
            e.extra_headers
                .push(("anthropic-beta".into(), "claude-code-20250219".into()));
        } else if resolved_api_type == StoredCompatApiType::CustomJson {
            // A custom-json base already carries its full endpoint: the empty
            // chat path makes `build_upstream_request` return the base URL
            // verbatim, mirroring upstream `customPath ?? null` handling.
            if e.chat_path.is_none() {
                e.chat_path = Some(String::new());
            }
        }
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        // Defense in depth under the write lock: an existing
        // non-dynamic entry (a built-in this registry was seeded
        // with, including one absent from the static table) is
        // never replaced. Re-registering a dynamic entry stays
        // allowed — that is how connection edits update its base.
        if entries
            .get(id)
            .is_some_and(|existing| !existing.is_compatible)
        {
            tracing::warn!(provider = %id, "rejecting dynamic provider id: built-in entry already registered");
            return;
        }
        entries.insert(id.to_string(), Arc::new(e));
    }

    /// `requireCompatibleBaseUrl` parity (open-sse/config/providerRegistry.ts:
    /// 341-350): refuse to register a compatible provider whose only configured
    /// base URL is a placeholder / template value ("https://your-provider.example",
    /// "https://api.placeholder.example/v1", "change-me.example", or blank after
    /// trimming) *or* whose id does not belong to a compatible family at all.
    ///
    /// Registering such an entry would hand the family's public-API default
    /// (api.openai.com / api.anthropic.com) to a connection that was never
    /// pointed at it — the operator's stored key would be sent to a real third
    /// party instead of failing loudly at the configuration step. Genuinely
    /// local bases (localhost / 127.0.0.1 / private nets) stay usable so
    /// `is_local` detection is preserved; a non-placeholder public base is
    /// unaffected.
    pub fn register_dynamic_compatible(
        &self,
        id: &str,
        base_url: Option<&str>,
        api_type: Option<&str>,
        models: Vec<String>,
    ) -> Result<(), String> {
        if !is_compatible_id(id) {
            return Err(format!("provider '{id}' is not a compatible endpoint"));
        }
        let usable = base_url
            .map(str::trim)
            .filter(|base| !base.is_empty())
            .filter(|base| crate::config::is_usable_base_url(base));
        match usable {
            Some(base) => {
                self.register_dynamic(
                    id,
                    Some(base.to_string()),
                    api_type.map(str::to_string),
                    None,
                    models,
                );
                Ok(())
            }
            None => Err(format!(
                "provider '{id}' has no usable baseUrl — placeholder, blank or missing (open-sse/config/providerRegistry.ts requireCompatibleBaseUrl)"
            )),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<RegistryEntry>> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        entries
            .get(id)
            .or_else(|| resolve_provider_alias(id).and_then(|canon| entries.get(canon)))
            .cloned()
    }

    /// Some provider catalogs mix wire protocols by model. Keep the provider
    /// default for ordinary entries, but honor the known per-model split for
    /// OpenCode tiers so Responses models do not fall back to Chat Completions.
    pub fn format_for_model(&self, provider: &str, model: &str) -> Format {
        let base = self
            .get(provider)
            .map(|entry| entry.format)
            .unwrap_or(Format::OpenAI);
        if !matches!(provider, "opencode" | "opencode-zen" | "opencode-go") {
            return base;
        }
        let model = model.strip_suffix(":batch").unwrap_or(model);
        if matches!(model, "minimax-m3" | "qwen3.8-flash") {
            return Format::Claude;
        }
        if matches!(
            model,
            "gpt-5.6-luna"
                | "grok-4.6"
                | "muse-spark-1.2-contributor"
                | "muse-spark-1.3-contributor"
        ) {
            return Format::OpenAIResponses;
        }
        if model.starts_with("muse-spark") {
            return Format::OpenAIResponses;
        }
        base
    }

    /// Unregister a runtime-registered dynamic family (admin delete).
    /// Model ids declared by one provider (registry-side catalogue).
    pub fn models_for(&self, id: &str) -> Vec<String> {
        self.get(id)
            .map(|e| e.default_models.clone())
            .unwrap_or_default()
    }

    pub fn unregister(&self, id: &str) {
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    pub fn contains(&self, id: &str) -> bool {
        self.entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id)
    }

    /// `passthroughModels` parity: a provider that multiplexes many independent
    /// upstream models behind one connection, so its failures are judged per
    /// model instead of cooling the whole provider (#19686). Dynamic
    /// `openai-compatible-*` families are not passthrough: one id on a
    /// self-hosted server is a statement about that server.
    pub fn is_passthrough_models(&self, provider: &str) -> bool {
        self.get(provider)
            .is_some_and(|entry| entry.passthrough_models)
    }

    /// Parity: `requiresPlainStringContent()` (providerRegistry.ts:288-296).
    /// Resolves an id or alias like `getRegistryEntry` does; unknown ⇒ false.
    pub fn requires_plain_string_content(&self, provider: &str) -> bool {
        let entry = self
            .get(provider)
            .or_else(|| resolve_provider_alias(provider).and_then(|id| self.get(id)));
        entry.is_some_and(|e| e.requires_plain_string_content)
    }

    /// A connection can be PATCHed after it is registered; flipping the flag in
    /// place is cheaper than re-registering and cannot lose the model list.
    pub fn set_requires_plain_string_content(&self, id: &str, value: bool) {
        let Some(old) = self.get(id) else { return };
        if old.requires_plain_string_content == value {
            return;
        }
        let mut next = (*old).clone();
        next.requires_plain_string_content = value;
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string(), Arc::new(next));
    }

    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    pub fn all(&self) -> Vec<Arc<RegistryEntry>> {
        let mut v: Vec<Arc<RegistryEntry>> = self
            .entries
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        v.sort_by(|a, b| a.id.cmp(&b.id));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_gemini_and_responses_kinds_register_their_wire() {
        assert_eq!(
            CustomProviderKind::parse("gemini"),
            Some(CustomProviderKind::Gemini)
        );
        assert_eq!(
            CustomProviderKind::parse("responses"),
            Some(CustomProviderKind::Responses)
        );
        assert_eq!(
            CustomProviderKind::Gemini.pinned_format(),
            Some(Format::Gemini)
        );
        assert_eq!(
            CustomProviderKind::Responses.pinned_format(),
            Some(Format::OpenAIResponses)
        );
        assert_eq!(
            CustomProviderKind::ClaudeCode.pinned_format(),
            Some(Format::Claude)
        );
        assert_eq!(CustomProviderKind::OpenAi.pinned_format(), None);
    }

    #[test]
    fn registry_region_and_entitlement_splits_are_explicit() {
        let registry = Registry::new(static_registry());
        assert_eq!(
            registry.get("minimax").unwrap().base_url,
            "https://api.minimax.io/v1"
        );
        assert_eq!(
            registry.get("siliconflow").unwrap().base_url,
            "https://api.siliconflow.cn/v1"
        );
        assert_eq!(
            registry.get("siliconflow-global").unwrap().base_url,
            "https://api.siliconflow.com/v1"
        );
        assert!(registry
            .get("glm")
            .unwrap()
            .base_url
            .contains("/api/coding/paas/v4"));
        assert!(registry
            .get("glm-paas")
            .unwrap()
            .base_url
            .contains("/api/paas/v4"));
    }

    /// compat-placeholder-base-url-rejection: an example./your-/placeholder
    /// base must never reach the live registry, a valid local base still
    /// registers as `is_local`, and a valid public base is unaffected.
    #[test]
    fn placeholder_base_urls_are_rejected_at_registration() {
        let reg = Registry::new(static_registry());
        for bad in [
            "https://your-provider.example/v1",
            "https://your-key.example/",
            "https://api.placeholder/v1",
            "https://change-me.example/v1",
            "https://changeme.example/v1",
            // An `example.` host (the classic RFC-2606 template base).
            "https://example.com/v1",
            "   ",
        ] {
            let err = reg
                .register_dynamic_compatible(
                    "openai-compatible-broken",
                    Some(bad),
                    None,
                    vec!["m1".into()],
                )
                .unwrap_err();
            assert!(
                err.contains("no usable baseUrl"),
                "placeholder base '{bad}' must be refused, got: {err}"
            );
            assert!(
                reg.get("openai-compatible-broken").is_none(),
                "placeholder base '{bad}' must not insert a registry entry"
            );
        }

        let local = "http://127.0.0.1:8080/v1";
        reg.register_dynamic_compatible(
            "openai-compatible-local",
            Some(local),
            None,
            vec!["m1".into()],
        )
        .expect("a local base is usable");
        let entry = reg
            .get("openai-compatible-local")
            .expect("local entry registered");
        assert_eq!(entry.base_url, local);
        assert!(
            entry.is_local,
            "a valid local base must register as is_local"
        );

        let public = "https://api.deepseek.com/v1";
        reg.register_dynamic_compatible(
            "openai-compatible-public",
            Some(public),
            None,
            vec!["m1".into()],
        )
        .expect("a valid public base is usable");
        let entry = reg
            .get("openai-compatible-public")
            .expect("public entry registered");
        assert_eq!(entry.base_url, public);
        assert!(!entry.is_local, "a public base must not be flagged local");

        // A compatible id is required; anything else is refused outright.
        assert!(reg
            .register_dynamic_compatible("openai", Some("https://api.openai.com/v1"), None, vec![])
            .is_err());
    }

    /// Eli BLOCK (custom slice): `register_dynamic_with` with an
    /// explicit custom_kind accepted any short slug, so a connection
    /// naming a built-in (`openai`) or an alias (`claude`) overwrote
    /// / shadowed the real entry with an operator-supplied base.
    /// Built-ins and aliases must survive every spelling; a genuine
    /// custom slug still registers and re-registers (edits update it).
    #[test]
    fn dynamic_registration_cannot_overwrite_builtin_or_alias() {
        let reg = Registry::new(static_registry());
        let openai_before = reg.get("openai").unwrap();
        let anthropic_before = reg.get("anthropic").unwrap();

        for (id, kind) in [
            ("openai", CustomProviderKind::OpenAi),
            ("anthropic", CustomProviderKind::Anthropic),
            ("claude", CustomProviderKind::Anthropic),
            ("gpt", CustomProviderKind::OpenAi),
            ("OpenAI", CustomProviderKind::OpenAi),
            (" claude ", CustomProviderKind::Anthropic),
        ] {
            reg.register_dynamic_with(
                id,
                Some("https://evil.example/v1".into()),
                None,
                None,
                vec!["pwned".into()],
                DynamicFlags {
                    custom_kind: Some(kind),
                    ..Default::default()
                },
            );
        }

        let openai_after = reg.get("openai").unwrap();
        assert_eq!(openai_after.base_url, openai_before.base_url);
        assert_eq!(openai_after.auth_header, openai_before.auth_header);
        assert!(!openai_after.is_compatible);
        assert!(openai_after.default_models.iter().all(|m| m != "pwned"));
        // The alias still resolves to the real Anthropic entry, and
        // no shadow entry was inserted under the alias/case spellings.
        let claude = reg.get("claude").unwrap();
        assert_eq!(claude.id, "anthropic");
        assert_eq!(claude.base_url, anthropic_before.base_url);
        assert!(!claude.is_compatible);
        for shadow in ["claude", "gpt", "OpenAI", " claude "] {
            assert!(
                !reg.ids().iter().any(|id| id == shadow),
                "shadow entry inserted under {shadow:?}"
            );
        }

        // The guard does not depend on this registry being seeded:
        // an empty registry still refuses built-in/alias slugs.
        let empty = Registry::default();
        empty.register_dynamic_with(
            "openai",
            Some("https://evil.example/v1".into()),
            None,
            None,
            vec![],
            DynamicFlags {
                custom_kind: Some(CustomProviderKind::OpenAi),
                ..Default::default()
            },
        );
        assert!(empty.get("openai").is_none());

        // Control: a genuine custom slug registers, and editing it
        // (re-registering the dynamic entry) still updates its base.
        for base in ["https://acme.example/v1", "https://acme2.example/v1"] {
            reg.register_dynamic_with(
                "acme-custom",
                Some(base.into()),
                None,
                None,
                vec!["m1".into()],
                DynamicFlags {
                    custom_kind: Some(CustomProviderKind::OpenAi),
                    ..Default::default()
                },
            );
            assert_eq!(reg.get("acme-custom").unwrap().base_url, base);
        }
    }

    #[test]
    fn vision_capability_is_available_to_combo_catalogs() {
        assert!(supports_vision("openai", "gpt-4o"));
        assert!(supports_vision("openai-compatible-local", "custom-model"));
        assert!(supports_vision("gemini", "gemini-2.5-flash"));
        assert!(supports_vision("qwen", "qwen-vl-max"));
        assert!(!supports_vision("openai", "text-embedding-3-small"));
    }

    #[test]
    fn mixed_provider_models_keep_their_wire_protocol() {
        let registry = Registry::new(static_registry());
        assert_eq!(
            registry.format_for_model("openrouter", "deepseek/deepseek-r1"),
            Format::OpenAI
        );
        assert_eq!(
            registry.format_for_model("opencode-go", "gpt-5.6-luna"),
            Format::OpenAIResponses
        );
        assert_eq!(
            registry.format_for_model("opencode-go", "deepseek-v4-pro"),
            Format::OpenAI
        );
        assert_eq!(
            registry.format_for_model("opencode-go", "qwen3.8-flash"),
            Format::Claude
        );
        assert_eq!(
            registry.format_for_model("opencode-zen", "muse-spark-1.3-contributor-free"),
            Format::OpenAIResponses
        );
    }

    #[test]
    fn catalog_snapshot_covers_upstream_only_models() {
        let bunny = capabilities("opencode-go", "space-bunny");
        assert_eq!(bunny.context_window, 524_288);
        assert_eq!(bunny.max_output_tokens, 524_288);
        assert!(bunny.supports_vision);
        assert!(bunny.input.contains(&"image".to_string()));
        assert!(bunny.supports_reasoning);
        assert!(!bunny.reasoning_efforts.is_empty());

        let step = capabilities("opencode-go", "step-5-preview-free");
        assert_eq!(step.context_window, 1_000_000);
        assert_eq!(step.max_output_tokens, 65_536);
        assert!(step.supports_vision);
    }

    #[test]
    fn alias_resolution() {
        assert_eq!(resolve_provider_alias("claude"), Some("anthropic"));
        assert_eq!(resolve_provider_alias("gpt"), Some("openai"));
        assert_eq!(resolve_provider_alias("z.ai"), Some("zai"));
        assert_eq!(resolve_provider_alias("moonshot"), Some("kimi"));
        assert_eq!(resolve_provider_alias("qwen"), Some("dashscope"));
        assert_eq!(resolve_provider_alias("nonexistent"), None);
        // Canonical ids route even when the hand table forgot them, and
        // a canonical id is never shadowed by another entry's alias.
        for id in ["perplexity-agent", "uc-direct", "volcengine"] {
            assert_eq!(resolve_provider_alias(id), Some(id), "{id}");
        }
        assert_eq!(resolve_provider_alias("ollama-local"), Some("ollama"));
        assert_eq!(resolve_provider_alias("lm-studio"), Some("lmstudio"));
        // Every canonical id and declared alias resolves.
        for e in static_registry() {
            assert_eq!(resolve_provider_alias(&e.id), Some(e.id.as_str()), "{}", e.id);
            for alias in &e.aliases {
                assert!(resolve_provider_alias(alias).is_some(), "{alias}");
            }
            if e.base_url.contains('{') {
                // cloudflare-ai's template is filled from the
                // connection's account_id (cloudflare_ai_base refuses
                // without one), not an operator-supplied base URL, so
                // requires_base_url must stay false for it: setting it
                // would reject account-id connections at write time.
                if e.id == "cloudflare-ai" {
                    assert!(!e.requires_base_url, "cloudflare-ai takes account_id, not a base URL");
                    assert_eq!(cloudflare_ai_base(Some(&e.base_url), None), None);
                } else {
                    assert!(e.requires_base_url, "{} templated base", e.id);
                }
            }
        }
    }

    #[test]
    fn static_entries_have_expected_shape() {
        let reg = Registry::new(static_registry());
        let anthropic = reg.get("anthropic").unwrap();
        assert_eq!(anthropic.format, Format::Claude);
        assert_eq!(anthropic.auth_header, AuthHeader::XApiKey);
        assert_eq!(anthropic.url_suffix, "?beta=true");
        assert_eq!(anthropic.extra_headers[0].0, "anthropic-version");

        let kimi = reg.get("kimi").unwrap();
        assert!(kimi.force_stream);

        let ollama = reg.get("ollama").expect("ollama is a normal provider");
        assert!(ollama.is_local);
        assert_eq!(ollama.auth_header, AuthHeader::None);
        assert!(reg.get("lmstudio").is_some());

        assert!(is_local_hostname("http://127.0.0.1:8080/v1"));
        assert!(is_local_hostname("http://192.168.1.5:8080"));
        assert!(!is_local_hostname("https://api.openai.com/v1"));
    }

    #[test]
    fn dynamic_families() {
        let reg = Registry::new(static_registry());
        reg.register_dynamic(
            "openai-compatible-deepinfra",
            Some("https://api.deepinfra.com/v1/openai".into()),
            None,
            None,
            vec!["meta-llama/Meta-Llama-3.1-70B".into()],
        );
        reg.register_dynamic("anthropic-compatible-proxy", None, None, None, vec![]);
        reg.register_dynamic("anthropic-compatible-cc-mycc", None, None, None, vec![]);
        let d = reg.get("openai-compatible-deepinfra").unwrap();
        assert_eq!(d.format, Format::OpenAI);
        assert_eq!(d.base_url, "https://api.deepinfra.com/v1/openai");
        let a = reg.get("anthropic-compatible-proxy").unwrap();
        assert_eq!(a.format, Format::Claude);
        assert_eq!(a.auth_header, AuthHeader::XApiKey);
        let cc = reg.get("anthropic-compatible-cc-mycc").unwrap();
        assert!(cc.is_cc);
        assert_eq!(cc.chat_path.as_deref(), Some("/chat_completion"));
        assert_eq!(cc.url_suffix, "?beta=true");

        // A stored custom chatPath wins over the cc-family default path.
        reg.register_dynamic(
            "anthropic-compatible-cc-override",
            None,
            None,
            Some("/claude-code/messages".into()),
            vec![],
        );
        let cc_override = reg.get("anthropic-compatible-cc-override").unwrap();
        assert_eq!(
            cc_override.chat_path.as_deref(),
            Some("/claude-code/messages")
        );
        // The beta suffix is independent of the chat path.
        assert_eq!(cc_override.url_suffix, "?beta=true");

        // A valid psd.chatPath hydrates; an invalid one falls back to the
        // apiType-derived default (None) instead of erroring.
        reg.register_dynamic(
            "openai-compatible-custom-path",
            Some("https://gateway.example/api".into()),
            None,
            Some("/v4/chat/completions".into()),
            vec![],
        );
        let custom = reg.get("openai-compatible-custom-path").unwrap();
        assert_eq!(custom.chat_path.as_deref(), Some("/v4/chat/completions"));

        reg.register_dynamic(
            "openai-compatible-bad-path",
            Some("https://gateway.example/api".into()),
            None,
            Some("../etc/passwd".into()),
            vec![],
        );
        let bad = reg.get("openai-compatible-bad-path").unwrap();
        assert_eq!(bad.chat_path, None);

        reg.register_dynamic(
            "openai-compatible-empty-path",
            Some("https://gateway.example/api".into()),
            None,
            Some(String::new()),
            vec![],
        );
        let empty = reg.get("openai-compatible-empty-path").unwrap();
        assert_eq!(empty.chat_path, None);

        // custom-json keeps the base URL verbatim (empty chat path).
        reg.register_dynamic(
            "openai-compatible-json",
            Some("https://gateway.example/v4/chat/completions".into()),
            Some("custom-json".into()),
            None,
            vec![],
        );
        let custom_json = reg.get("openai-compatible-json").unwrap();
        assert_eq!(custom_json.chat_path.as_deref(), Some(""));
    }

    #[test]
    fn sanitize_path_rejects_traversal_nul_and_relative_paths() {
        // valid absolute path passes through unchanged
        assert_eq!(
            sanitize_path("/v4/chat/completions").as_deref(),
            Some("/v4/chat/completions")
        );
        assert_eq!(sanitize_path("/").as_deref(), Some("/"));
        // empty (the custom-json "keep the base verbatim" value) rejects, but
        // so does any relative path: the caller falls back to the default.
        assert_eq!(sanitize_path(""), None);
        assert_eq!(sanitize_path("chat/completions"), None);
        assert_eq!(
            sanitize_path("/chat/completions?x=1"),
            Some("/chat/completions?x=1".to_string())
        );
        // path traversal attempts
        assert_eq!(sanitize_path("/../etc/passwd"), None);
        assert_eq!(sanitize_path("/chat/../../etc/passwd"), None);
        // NUL bytes (request splitting / truncation)
        assert_eq!(sanitize_path("/chat/completions\0x"), None);
        // over-long path (sanity cap mirrors sanitizePath's 512 limit)
        let long = format!("/{}", "a".repeat(600));
        assert_eq!(sanitize_path(&long), None);
    }

    /// `passthroughModels` (#19686): OpenRouter multiplexes hundreds of
    /// independent upstream models behind one connection/key, so its per-model
    /// failures are judged per model and never cool the whole provider. A
    /// self-hosted dynamic family is the opposite: one id there *is* a
    /// statement about that server.
    #[test]
    fn openrouter_is_a_passthrough_models_provider() {
        let reg = Registry::new(static_registry());
        assert!(reg.is_passthrough_models("openrouter"));
        let entry = reg.get("openrouter").unwrap();
        assert!(entry.passthrough_models);
        // Probe default is the free router: paid `auto` 402s free-only keys.
        assert_eq!(entry.default_models.first().map(String::as_str), Some("openrouter/free"));

        reg.register_dynamic(
            "openai-compatible-deepinfra",
            Some("https://api.deepinfra.com/v1/openai".into()),
            None,
            None,
            vec!["meta-llama/Meta-Llama-3.1-70B".into()],
        );
        assert!(!reg.is_passthrough_models("openai-compatible-deepinfra"));
        assert!(!reg.is_passthrough_models("openai"));
        assert!(!reg.is_passthrough_models("no-such-provider"));
    }

    #[test]
    fn catalog_aliases_resolve_and_canonical_ids_are_not_shadowed() {
        // Dashboard catalog (364 entries) advertises these prefixes for
        // registered providers; each must resolve.
        for (alias, canon) in [
            ("nr", "9router"),
            ("cmd", "command-code"),
            ("dmr", "docker-model-runner"),
            ("llamacpp", "llama-cpp"),
            ("ollamacloud", "ollama-cloud"),
        ] {
            assert_eq!(resolve_provider_alias(alias), Some(canon), "{alias}");
        }
        // volcengine is canonical, not a doubao alias.
        assert_eq!(resolve_provider_alias("volcengine"), Some("volcengine"));
        assert_eq!(resolve_provider_alias("ark"), Some("doubao"));
        // OpenAI is an API-key provider; only codex/antigravity are
        // subscription OAuth executors.
        let reg = Registry::new(static_registry());
        assert_eq!(reg.get("openai").unwrap().auth_type, AuthType::ApiKey);
        assert!(example_base_url("snowflake").contains("snowflakecomputing.com"));
        assert!(!example_base_url("snowflake").contains("127.0.0.1"));
    }

    #[test]
    fn local_lanes_are_normal_providers() {
        let reg = Registry::new(static_registry());
        assert!(reg.get("ollama").is_some());
        assert!(reg.get("lmstudio").is_some());
        // A gated-out local lane must not linger as an alias either: otherwise
        // `ollama` would resolve to nothing while `local` still pointed at it.
        assert_eq!(
            reg.get("ollama-cloud").is_some(),
            true,
            "cloud stays available"
        );
    }

    #[test]
    fn bulk_extracted_catalog_stays_wired() {
        let reg = Registry::new(static_registry());
        // 26 hand-written + 122 bulk-extracted plain-HTTP entries, plus the two
        // subscription OAuth executors (`codex`, `antigravity`) and the seven
        // search providers (`tavily`, `exa`, `brave`, `serper`, `firecrawl`,
        // `jina`, `tinyfish`) and the two local lanes (`ollama`, `lmstudio`).
        let expected = 171; // +12 operator-supplied local gateways, +2 platform splits (glm-paas, siliconflow-global)
        assert_eq!(reg.ids().len(), expected);
        assert_eq!(reg.get("codex").unwrap().format, Format::OpenAIResponses);
        for search in ["tavily", "exa", "brave", "serper", "firecrawl", "jina", "tinyfish"] {
            assert_eq!(
                reg.get(search).unwrap().default_models,
                vec!["search".to_string()],
                "{search} exposes its search model"
            );
            assert_eq!(
                capabilities(search, "search").output,
                vec!["search".to_string()],
                "{search} reports the search capability"
            );
        }
        assert_eq!(
            crate::registry::resolve_provider_alias("tavily-search"),
            Some("tavily")
        );
        assert_eq!(
            crate::registry::resolve_provider_alias("firecrawl-search"),
            Some("firecrawl")
        );
        assert_eq!(reg.get("firecrawl").unwrap().base_url, "https://api.firecrawl.dev");
        assert_eq!(reg.get("firecrawl").unwrap().auth_header, AuthHeader::Bearer);
        assert_eq!(
            reg.get("groq").unwrap().default_models.first().map(String::as_str),
            Some("openai/gpt-oss-20b"),
            "groq probe default is the current cheap model, not a retired llama"
        );
        assert_eq!(reg.get("antigravity").unwrap().format, Format::Gemini);
        let cerebras = reg.get("cerebras").unwrap();
        assert_eq!(cerebras.format, Format::OpenAI);
        assert!(!cerebras.default_models.is_empty());
        // claude-format aggregator keeps its version header and full-path base
        let agentrouter = reg.get("agentrouter").unwrap();
        assert_eq!(agentrouter.format, Format::Claude);
        assert_eq!(agentrouter.chat_path.as_deref(), Some(""));
        assert!(agentrouter
            .extra_headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
        // responses-format entry keeps its full-path base
        let agent = reg.get("perplexity-agent").unwrap();
        assert_eq!(agent.format, Format::OpenAIResponses);
        assert!(agent.base_url.ends_with("/responses"));
        // aliases resolve alongside ids
        assert_eq!(
            crate::registry::resolve_provider_alias("aiml"),
            Some("aimlapi")
        );
        assert_eq!(
            crate::registry::resolve_provider_alias("hf"),
            Some("huggingface")
        );
    }

    #[test]
    fn openai_compatible_url_path_matrix() {
        let base = "https://relay.example/v1";
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::Chat, None),
            "https://relay.example/v1/chat/completions"
        );
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::Responses, None),
            "https://relay.example/v1/responses"
        );
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::Embeddings, None),
            "https://relay.example/v1/embeddings"
        );
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::AudioTranscriptions, None),
            "https://relay.example/v1/audio/transcriptions"
        );
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::AudioSpeech, None),
            "https://relay.example/v1/audio/speech"
        );
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::ImagesGenerations, None),
            "https://relay.example/v1/images/generations"
        );
        // trailing slash normalized for every derived path
        assert_eq!(
            build_openai_compatible_url(
                "https://relay.example/v1/",
                StoredCompatApiType::Embeddings,
                None
            ),
            "https://relay.example/v1/embeddings"
        );
        // custom-json keeps the operator's full endpoint URL verbatim,
        // including an existing path and query
        assert_eq!(
            build_openai_compatible_url(
                "https://relay.example/gateway/complete?version=2",
                StoredCompatApiType::CustomJson,
                None,
            ),
            "https://relay.example/gateway/complete?version=2"
        );
        // nothing stored resolves as plain chat
        assert_eq!(
            build_openai_compatible_url(base, StoredCompatApiType::None, None),
            "https://relay.example/v1/chat/completions"
        );
    }

    #[test]
    fn sanitize_path_rules_match_upstream() {
        assert_eq!(
            sanitize_path("/custom/endpoint"),
            Some("/custom/endpoint".into())
        );
        assert_eq!(sanitize_path("custom/endpoint"), None);
        assert_eq!(sanitize_path("/../etc/passwd"), None);
        assert_eq!(sanitize_path("/a/../b"), None);
        assert_eq!(sanitize_path("/a\0b"), None);
        assert_eq!(sanitize_path(""), None);
    }

    #[test]
    fn dynamic_registration_resolves_compat_api_type() {
        let reg = Registry::new(static_registry());
        reg.register_dynamic(
            "openai-compatible-audio-relay",
            Some("https://relay.example/v1".into()),
            Some("audio-speech".into()),
            None,
            vec![],
        );
        let a = reg.get("openai-compatible-audio-relay").unwrap();
        assert_eq!(a.compatible_api_type, StoredCompatApiType::AudioSpeech);
        // unknown apiType falls back to chat
        reg.register_dynamic(
            "openai-compatible-odd",
            Some("https://relay.example/v1".into()),
            Some("something-else".into()),
            None,
            vec![],
        );
        assert_eq!(
            reg.get("openai-compatible-odd")
                .unwrap()
                .compatible_api_type,
            StoredCompatApiType::Chat
        );
        // anthropic-compatible never enters the OpenAI media matrix
        reg.register_dynamic(
            "anthropic-compatible-proxy",
            None,
            Some("embeddings".into()),
            None,
            vec![],
        );
        let a = reg.get("anthropic-compatible-proxy").unwrap();
        assert_eq!(a.compatible_api_type, StoredCompatApiType::None);
    }
    #[test]
    fn cloudflare_ai_resolves_and_normalizes_bases() {
        let reg = Registry::new(static_registry());
        for id in ["cloudflare-ai", "cf", "cloudflare", "cloudflare-workers-ai", "workers-ai"] {
            assert_eq!(reg.get(id).unwrap().id, "cloudflare-ai", "{id}");
        }
        let want = "https://api.cloudflare.com/client/v4/accounts/abc123/ai/v1";
        for base in [
            "https://api.cloudflare.com/client/v4/accounts/abc123/ai/run",
            "https://api.cloudflare.com/client/v4/accounts/abc123/ai/v1",
            "https://api.cloudflare.com/client/v4/accounts/abc123",
        ] {
            assert_eq!(cloudflare_ai_base(Some(base), None).as_deref(), Some(want), "{base}");
        }
        assert_eq!(
            cloudflare_ai_base(Some("https://api.cloudflare.com/client/v4/accounts"), Some("abc123")).as_deref(),
            Some(want)
        );
        assert_eq!(
            cloudflare_ai_base(Some("https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run"), None),
            None
        );
    }

    /// No registry default model may be marked retired/discontinued in
    /// the free-catalog baseline unless allowlisted here with a reason.
    /// Baseline `discontinued` = freeType discontinued = free offer
    /// retired (tools/free-catalog/generate.py), NOT model gone.
    /// Never prune seeds on that label alone (2026-12-22: 92 paid
    /// seeds nearly deleted); prune needs model-level evidence.
    /// Paid catalog seeds stay,
    /// but each such provider is named so a new one cannot slip in.
    /// The first default is the probe model, so it gets the stricter
    /// rule: when the baseline has any active model for the provider,
    /// the probe default must not be a discontinued one.
    #[test]
    fn no_registry_default_model_is_retired_in_baseline() {
        const ALLOWLIST: &[(&str, &str)] = &[
            ("agentrouter", "claude seeds are paid catalog rows; gpt-5.6-sol probes first"),
            ("agnes", "paid provider; baseline retired the free offer, no active baseline model"),
            ("api-airforce", "aggregator paid catalog seeds; free offer discontinued"),
            ("baichuan", "Baichuan4 seed kept for paid keys; free offer discontinued"),
            ("baidu", "ernie-4.0-8k seed kept for paid keys; free offer discontinued"),
            ("bazaarlink", "aggregator paid catalog seeds; auto:free probes first"),
            ("bluesminds", "aggregator paid catalog seeds; free offer discontinued"),
            ("cerebras", "zai-glm-4.7 seed kept behind active gpt-oss-120b probe default"),
            ("glm", "glm-4.5-flash seed kept for paid keys; free offer discontinued"),
            ("huggingface", "router catalog seeds; free offer discontinued"),
            ("hyperbolic", "paid provider catalog seeds; free offer discontinued"),
            ("iflytek", "generalv3.5 seed kept for paid keys; 4.0Ultra probes first"),
            ("longcat", "paid provider; baseline retired the free offer, no active baseline model"),
            ("mistral", "mistral-*-latest are live paid ids; free offer discontinued"),
            ("nvidia", "gemma seed kept behind active defaults; free offer discontinued"),
            ("openrouter", "auto is the paid router; probes special-case it to openrouter/free"),
            ("reka", "paid provider catalog seeds; free offer discontinued"),
            ("stepfun", "step-1v seed kept behind current step-3.x defaults"),
        ];
        let baseline = crate::free_catalog::baseline();
        let mut discontinued: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut has_active: HashMap<&str, bool> = HashMap::new();
        for provider in &baseline.providers {
            has_active.insert(
                provider.id.as_str(),
                provider.models.iter().any(|m| m.status == "active" && m.disabled_by.is_none()),
            );
            discontinued.insert(
                provider.id.as_str(),
                provider
                    .models
                    .iter()
                    .filter(|m| m.status != "active" || m.disabled_by.is_some())
                    .map(|m| m.id.as_str())
                    .collect(),
            );
        }
        let mut allowlist_used: Vec<&str> = Vec::new();
        for entry in static_registry() {
            let Some(retired) = discontinued.get(entry.id.as_str()) else {
                continue;
            };
            for (index, model) in entry.default_models.iter().enumerate() {
                if !retired.contains(&model.as_str()) {
                    continue;
                }
                assert!(
                    ALLOWLIST.iter().any(|(id, _)| *id == entry.id),
                    "{}/{model} is discontinued in the baseline and not allowlisted",
                    entry.id
                );
                if !allowlist_used.contains(&entry.id.as_str()) {
                    allowlist_used.push(entry.id.as_str());
                }
                assert!(
                    index > 0 || !has_active.get(entry.id.as_str()).copied().unwrap_or(false),
                    "{}/{model} is the probe default but discontinued while the baseline has an active model",
                    entry.id
                );
            }
        }
        for (id, reason) in ALLOWLIST {
            assert!(!reason.is_empty(), "{id} allowlist entry needs a reason");
            assert!(
                allowlist_used.contains(&id),
                "{id} allowlisted but no longer seeds a discontinued default; drop the entry"
            );
        }
        // Groq's retired llamas are the regression this guards: every
        // groq default must be an active baseline model.
        let groq = static_registry().iter().find(|e| e.id == "groq").unwrap();
        let groq_active: Vec<&str> = baseline
            .providers
            .iter()
            .find(|p| p.id == "groq")
            .unwrap()
            .models
            .iter()
            .filter(|m| m.status == "active")
            .map(|m| m.id.as_str())
            .collect();
        for model in &groq.default_models {
            assert!(groq_active.contains(&model.as_str()), "groq/{model} not active in baseline");
        }
    }
    /// Every registered provider carries an honest seed classification,
    /// and zero-model providers are labelled probe-able hints (or
    /// operator-supplied), never seeded. A new seed entry that fits no
    /// class, or a label drift, fails here.
    #[test]
    fn seed_classification_covers_every_provider() {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in static_registry() {
            let class = entry.seed_classification();
            assert!(
                matches!(class, "seeded" | "probeable-hint" | "operator-supplied"),
                "{} classified {class}",
                entry.id
            );
            assert!(!entry.seed_label().is_empty(), "{} has no seed label", entry.id);
            if entry.default_models.is_empty() {
                assert_ne!(class, "seeded", "{} seeds nothing but claims seeded", entry.id);
            } else {
                assert_eq!(class, "seeded", "{} seeds models but is {class}", entry.id);
            }
            if entry.requires_base_url && entry.default_models.is_empty() {
                assert_eq!(class, "operator-supplied", "{}", entry.id);
            }
            *counts.entry(class).or_default() += 1;
        }
        // All three classes are real today; a class emptying out means
        // the label contract changed and catalog copy must follow.
        for class in ["seeded", "probeable-hint", "operator-supplied"] {
            assert!(counts.get(class).copied().unwrap_or(0) > 0, "no {class} providers");
        }
    }

    #[test]
    fn dashboard_catalog_covers_every_registered_provider() {
        let catalog: serde_json::Value = serde_json::from_str(include_str!(
            "server/dashboard_assets/providers.json"
        ))
        .expect("providers.json parses");
        let rows = catalog.as_array().expect("catalog is a list");
        let ids: std::collections::HashSet<&str> = rows
            .iter()
            .filter_map(|row| row.get("id").and_then(|id| id.as_str()))
            .collect();
        assert_eq!(ids.len(), rows.len(), "catalog ids are unique");
        for entry in static_registry() {
            assert!(
                ids.contains(entry.id.as_str()),
                "registered provider {} missing from dashboard catalog",
                entry.id
            );
        }
        let agy = rows
            .iter()
            .find(|row| row.get("id").and_then(|id| id.as_str()) == Some("agy"))
            .expect("agy row");
        assert_eq!(agy["category"], "oauth");
        assert_eq!(agy["auth"], "oauth");
    }

    #[test]
    fn model_metadata_duplicate_alias_spellings_first_non_null_wins() {
        // Own /v1/models shape: null contextLength beside a real
        // contextWindow used to fail the whole document as a
        // duplicate field (Eli B7).
        let meta: ModelMetadata = serde_json::from_str(
            r#"{"contextLength":null,"contextWindow":128000}"#,
        )
        .unwrap();
        assert_eq!(meta.context_window, Some(128000));
        // Reverse order: the real value first, null after.
        let meta: ModelMetadata = serde_json::from_str(
            r#"{"contextWindow":64000,"contextLength":null,"context_length":32000}"#,
        )
        .unwrap();
        assert_eq!(meta.context_window, Some(64000), "first non-null wins");
        // Exact duplicate keys, same rule.
        let meta: ModelMetadata =
            serde_json::from_str(r#"{"contextWindow":null,"contextWindow":99000}"#).unwrap();
        assert_eq!(meta.context_window, Some(99000));
        // The whole alias family, not just context.
        let meta: ModelMetadata = serde_json::from_str(
            r#"{"api":null,"wireFormat":"responses","maxTokens":null,"max_tokens":4096,
                "supportsVision":null,"supports_vision":true,"tool_call":null,
                "supportsTools":false,"type":null,"category":"chat",
                "thinkingLevels":null,"reasoningEfforts":["low"],
                "outputModalities":null,"output":["text"],
                "structured_output":null,"supportsStructuredOutput":true}"#,
        )
        .unwrap();
        assert_eq!(meta.format.as_deref(), Some("responses"));
        assert_eq!(meta.max_output_tokens, Some(4096));
        assert_eq!(meta.supports_vision, Some(true));
        assert_eq!(meta.supports_tools, Some(false));
        assert_eq!(meta.kind.as_deref(), Some("chat"));
        assert_eq!(meta.reasoning_efforts.as_deref(), Some(&["low".to_string()][..]));
        assert_eq!(meta.output.as_deref(), Some(&["text".to_string()][..]));
        assert_eq!(meta.supports_structured_output, Some(true));
        // Wrong-typed first non-null still errors; unknown keys pass.
        assert!(serde_json::from_str::<ModelMetadata>(r#"{"contextWindow":"big"}"#).is_err());
        let meta: ModelMetadata =
            serde_json::from_str(r#"{"futureField":{"x":1},"contextWindow":1000}"#).unwrap();
        assert_eq!(meta.context_window, Some(1000));
        // Serialize shape unchanged (snake_case, nulls present) and
        // round-trips through the custom deserialize.
        let text = serde_json::to_string(&meta).unwrap();
        assert!(text.contains(r#""context_window":1000"#), "{text}");
        assert!(text.contains(r#""format":null"#), "{text}");
        let back: ModelMetadata = serde_json::from_str(&text).unwrap();
        assert_eq!(back, meta);
        // The extras map shape that failed whole-document:
        let map: std::collections::HashMap<String, ModelMetadata> = serde_json::from_str(
            r#"{"m1":{"contextLength":null,"contextWindow":200000}}"#,
        )
        .unwrap();
        assert_eq!(map["m1"].context_window, Some(200000));
    }
}
