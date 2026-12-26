//! Per-provider capability tags, replacing the catalogue `serviceKinds`
//! field in API payloads and the dashboard.
//!
//! Tags are derived, never hand-listed per provider (one curated
//! exception below): catalogue service kinds/flags, the provider's
//! known models' resolved capabilities, and the free-provider
//! catalog's model modalities all contribute. A tag appears only when
//! a source states the capability; absence means "not catalogued",
//! not "cannot". Vocabulary, in display order: `llm`, `vision`,
//! `image`, `video`, `voice`, `embedding`, `search`, `fetch`,
//! `tools`, `reasoning`, `pdf`.

use std::collections::{BTreeSet, HashMap};

use crate::state::AppState;

const TAG_ORDER: &[&str] = &[
    "llm", "vision", "image", "video", "voice", "embedding", "search", "fetch", "tools",
    "reasoning", "pdf",
];

/// Providers whose catalogue row understates what the service plainly
/// offers, so derivation alone would lie by omission. Cloudflare
/// Workers AI is catalogued as `llm` only, yet serves Whisper voice
/// models, embedding models, and image generation on the same key;
/// OpenAI likewise serves voice/embedding/image beside chat. Keep
/// this table tiny and factual — everything else derives.
fn curated_tags(provider: &str) -> &'static [&'static str] {
    match provider {
        "cloudflare-ai" => &["llm", "vision", "image", "voice", "embedding"],
        "openai" => &["llm", "vision", "image", "voice", "embedding"],
        _ => &[],
    }
}

fn add_modality(tags: &mut BTreeSet<&'static str>, modality: &str, output: bool) {
    match modality.trim().to_ascii_lowercase().as_str() {
        "text" => {
            tags.insert("llm");
        }
        "image" => {
            tags.insert(if output { "image" } else { "vision" });
        }
        "audio" | "voice" | "speech" => {
            tags.insert("voice");
        }
        "video" => {
            tags.insert("video");
        }
        "embedding" | "embeddings" => {
            tags.insert("embedding");
        }
        "pdf" => {
            tags.insert("pdf");
        }
        _ => {}
    }
}

/// Derive the tag set for one provider. `catalog_row` is its
/// `providers.json` row when it has one; `models` are the model ids
/// the gateway knows for it (registry defaults plus connection
/// lists); `api_type` is a custom endpoint's declared type.
pub fn capability_tags(
    state: &AppState,
    provider: &str,
    catalog_row: Option<&serde_json::Value>,
    models: &[String],
    api_type: Option<&str>,
) -> Vec<String> {
    capability_tags_visible(state, provider, catalog_row, models, api_type, false)
}

/// `visible_only`: connected provider — model-derived tags come from
/// the visible model list only, never hidden/catalogue models.
pub fn capability_tags_visible(
    state: &AppState,
    provider: &str,
    catalog_row: Option<&serde_json::Value>,
    models: &[String],
    api_type: Option<&str>,
    visible_only: bool,
) -> Vec<String> {
    capability_tags_with(
        provider,
        catalog_row,
        models,
        api_type,
        visible_only,
        |model| state.capabilities_for_model(provider, model),
        || {
            let slug = crate::registry::short_provider_slug(provider);
            crate::free_catalog::baseline()
                .providers
                .iter()
                .find(|p| p.id == provider || p.id == slug)
        },
    )
}

/// Snapshot index for a batch of tag queries (the provider catalog
/// asks per row): per model, `capabilities_for_model` rescanned
/// every connection for discovered metadata and the whole override
/// list (twice: exact, then wildcard), and each unconnected row
/// rescanned the free-catalog baseline for its entry. The index
/// reads the caller's connection snapshot, the override list and
/// the baseline once; application order (connection order for
/// metadata, exact override beats wildcard, first free-catalog
/// entry matching id-or-slug) and therefore tags are identical.
pub struct CapabilityTagsIndex {
    /// (provider, model) -> discovered metadata in connection order.
    metadata: HashMap<(String, String), Vec<crate::registry::ModelMetadata>>,
    /// (provider, model) -> first override row for that pair.
    overrides: HashMap<(String, String), crate::registry::ModelMetadata>,
    /// Free-catalog provider id -> (baseline position, first entry).
    free: HashMap<&'static str, (usize, &'static crate::free_catalog::CatalogProvider)>,
}

impl CapabilityTagsIndex {
    pub fn new(
        state: &AppState,
        connections: &[crate::server::providers_admin::ProviderConnection],
    ) -> Self {
        let mut metadata: HashMap<(String, String), Vec<crate::registry::ModelMetadata>> =
            HashMap::new();
        for connection in connections.iter().filter(|c| c.enabled) {
            for (model, meta) in &connection.model_metadata {
                metadata
                    .entry((connection.provider.clone(), model.clone()))
                    .or_default()
                    .push(meta.clone());
            }
        }
        let mut overrides: HashMap<(String, String), crate::registry::ModelMetadata> =
            HashMap::new();
        for row in state.capability_overrides.list() {
            overrides
                .entry((row.provider, row.model))
                .or_insert(row.capabilities);
        }
        let mut free: HashMap<
            &'static str,
            (usize, &'static crate::free_catalog::CatalogProvider),
        > = HashMap::new();
        for (position, entry) in crate::free_catalog::baseline().providers.iter().enumerate() {
            free.entry(entry.id.as_str()).or_insert((position, entry));
        }
        Self {
            metadata,
            overrides,
            free,
        }
    }

    pub(crate) fn capabilities_for_model(
        &self,
        provider: &str,
        model: &str,
    ) -> crate::registry::ModelCapabilities {
        let mut capabilities = crate::registry::capabilities(provider, model);
        if let Some(metas) = self
            .metadata
            .get(&(provider.to_string(), model.to_string()))
        {
            for meta in metas {
                capabilities.apply_metadata(meta);
            }
        }
        // Operator override wins over inference and discovery alike;
        // exact provider beats wildcard, as in the store lookup.
        if let Some(meta) = self
            .overrides
            .get(&(provider.to_string(), model.to_string()))
            .or_else(|| self.overrides.get(&("*".to_string(), model.to_string())))
        {
            capabilities.apply_metadata(meta);
        }
        capabilities
    }

    /// [`capability_tags_visible`] judged against this snapshot.
    pub fn tags_visible(
        &self,
        provider: &str,
        catalog_row: Option<&serde_json::Value>,
        models: &[String],
        api_type: Option<&str>,
        visible_only: bool,
    ) -> Vec<String> {
        capability_tags_with(
            provider,
            catalog_row,
            models,
            api_type,
            visible_only,
            |model| self.capabilities_for_model(provider, model),
            || {
                // First baseline entry matching id OR slug: the
                // earlier of the two first-match positions.
                let slug = crate::registry::short_provider_slug(provider);
                match (self.free.get(provider), self.free.get(slug)) {
                    (Some(a), Some(b)) => Some(if a.0 <= b.0 { a.1 } else { b.1 }),
                    (Some(a), None) => Some(a.1),
                    (None, Some(b)) => Some(b.1),
                    (None, None) => None,
                }
            },
        )
    }
}

fn capability_tags_with(
    provider: &str,
    catalog_row: Option<&serde_json::Value>,
    models: &[String],
    api_type: Option<&str>,
    visible_only: bool,
    capabilities_for_model: impl Fn(&str) -> crate::registry::ModelCapabilities,
    free_entry: impl Fn() -> Option<&'static crate::free_catalog::CatalogProvider>,
) -> Vec<String> {
    let mut tags: BTreeSet<&'static str> = BTreeSet::new();
    tags.extend(curated_tags(provider));

    if let Some(row) = catalog_row {
        if let Some(kinds) = row.get("serviceKinds").and_then(|v| v.as_array()) {
            for kind in kinds.iter().filter_map(|k| k.as_str()) {
                match kind {
                    "llm" => tags.insert("llm"),
                    "imageToText" => tags.insert("vision"),
                    "image" => tags.insert("image"),
                    "video" => tags.insert("video"),
                    "embedding" => tags.insert("embedding"),
                    "audio" | "tts" | "stt" => tags.insert("voice"),
                    "webSearch" => tags.insert("search"),
                    "webFetch" => tags.insert("fetch"),
                    _ => false,
                };
            }
        }
        if row.get("imageOnly").and_then(|v| v.as_bool()) == Some(true) {
            tags.insert("image");
        }
        if row.get("videoGen").and_then(|v| v.as_bool()) == Some(true) {
            tags.insert("video");
        }
        if row.get("embeddingRerank").and_then(|v| v.as_bool()) == Some(true) {
            tags.insert("embedding");
        }
        match row.get("category").and_then(|v| v.as_str()) {
            Some("audio") => tags.insert("voice"),
            Some("search") => tags.insert("search"),
            _ => false,
        };
    }

    match api_type.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
        Some("embeddings") => tags.insert("embedding"),
        Some("audio-transcriptions") | Some("audio-speech") => tags.insert("voice"),
        Some("images-generations") => tags.insert("image"),
        _ => false,
    };

    for model in models {
        let caps = capabilities_for_model(model);
        if caps.supports_vision {
            tags.insert("vision");
        }
        if caps.supports_pdf {
            tags.insert("pdf");
        }
        if caps.supports_reasoning {
            tags.insert("reasoning");
        }
        if caps.supports_tools == Some(true) {
            tags.insert("tools");
        }
        for modality in &caps.input {
            add_modality(&mut tags, modality, false);
        }
        for modality in &caps.output {
            add_modality(&mut tags, modality, true);
        }
    }

    // Free-provider catalog: active models' stated modalities/flags.
    // Its `image` modality is input-side (vision), matching how the
    // catalog records multimodal chat models.
    if !visible_only {
    if let Some(entry) = free_entry() {
        for model in entry.models.iter().filter(|m| m.status == "active") {
            for modality in &model.modalities {
                add_modality(&mut tags, modality, false);
            }
            if model.vision == Some(true) {
                tags.insert("vision");
            }
            if model.thinking == Some(true) {
                tags.insert("reasoning");
            }
            if model.tools == Some(true) {
                tags.insert("tools");
            }
        }
    }
    }

    TAG_ORDER
        .iter()
        .filter(|tag| tags.contains(*tag))
        .map(|tag| tag.to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> AppState {
        AppState::for_tests(Vec::new(), None)
    }

    #[test]
    fn cloudflare_tags_cover_llm_voice_embedding() {
        let row = serde_json::json!({"id":"cloudflare-ai","serviceKinds":["llm"]});
        let tags = capability_tags(&state(), "cloudflare-ai", Some(&row), &[], None);
        for expected in ["llm", "voice", "embedding"] {
            assert!(tags.iter().any(|t| t == expected), "{expected} in {tags:?}");
        }
    }

    #[test]
    fn tags_derive_from_kinds_flags_and_api_type() {
        let row = serde_json::json!({
            "id":"x","serviceKinds":["llm","imageToText","webSearch","webFetch"],
            "videoGen":true,"category":"apikey"
        });
        let tags = capability_tags(&state(), "x", Some(&row), &[], None);
        assert_eq!(tags, ["llm", "vision", "video", "search", "fetch"]);
        let tags = capability_tags(&state(), "ew", None, &[], Some("embeddings"));
        assert_eq!(tags, ["embedding"]);
        let tags = capability_tags(&state(), "ew", None, &[], Some("audio-speech"));
        assert_eq!(tags, ["voice"]);
    }
}
