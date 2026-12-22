//! Unit tests for `get_openai_compatible_type` (`shards-or/custom-endpoint-port`
//! port item `openai-compatible-api-type-parsing`).
//!
//! Covers: each valid configured apiType, unknown apiType (falls back to
//! plain chat), each legacy `openai-compatible-<type>` id form (bare and
//! suffixed), the anchored-suffix trap, and non-compatible ids.

use omniroute_rust::registry::{
    get_openai_compatible_type, ProviderFormat, Registry, StoredCompatApiType, static_registry,
};

fn reg() -> Registry {
    Registry::new(static_registry())
}

#[test]
fn get_openai_compatible_type_honors_every_configured_api_type() {
    let matrix = [
        ("openai-responses", StoredCompatApiType::Responses),
        ("responses", StoredCompatApiType::Responses),
        ("chat", StoredCompatApiType::Chat),
        ("openai", StoredCompatApiType::Chat),
        ("embeddings", StoredCompatApiType::Embeddings),
        ("audio-transcriptions", StoredCompatApiType::AudioTranscriptions),
        ("audio-speech", StoredCompatApiType::AudioSpeech),
        ("images-generations", StoredCompatApiType::ImagesGenerations),
        ("custom-json", StoredCompatApiType::CustomJson),
    ];
    for (raw, expected) in matrix {
        assert_eq!(
            get_openai_compatible_type("openai-compatible-node", StoredCompatApiType::from_raw(raw)),
            expected,
            "configured apiType `{raw}` must be honored"
        );
    }
}

#[test]
fn unknown_api_type_falls_back_to_plain_chat() {
    // Case is normalized by `from_raw`, so a capitalized variant is valid.
    assert_eq!(StoredCompatApiType::from_raw("OpenAI-Responses"), StoredCompatApiType::Responses);
    // Truly unknown / unsupported values fall back to chat.
    for raw in ["", "gpt-4", "responsible-ai", "chat-completions"] {
        let stored = StoredCompatApiType::from_raw(raw);
        assert_eq!(
            get_openai_compatible_type("openai-compatible-node", stored),
            StoredCompatApiType::Chat,
            "unknown/unsupported apiType `{raw}` must fall back to chat"
        );
        // ...and through register_dynamic it still resolves to plain OpenAI.
        let r = reg();
        let id = "openai-compatible-unknown-type";
        r.register_dynamic(id, Some("http://127.0.0.1:9/v1".into()), Some(raw.into()), None, vec![]);
        let entry = r.get(id).unwrap();
        assert_eq!(entry.format, ProviderFormat::OpenAI, "unknown apiType `{raw}`");
        assert_eq!(entry.compatible_api_type, StoredCompatApiType::Chat);
    }
}

#[test]
fn legacy_bare_ids_resolve_to_their_type() {
    let cases = [
        ("openai-compatible-responses", StoredCompatApiType::Responses),
        ("openai-compatible-chat", StoredCompatApiType::Chat),
        ("openai-compatible-embeddings", StoredCompatApiType::Embeddings),
        (
            "openai-compatible-audio-transcriptions",
            StoredCompatApiType::AudioTranscriptions,
        ),
        ("openai-compatible-audio-speech", StoredCompatApiType::AudioSpeech),
        (
            "openai-compatible-images-generations",
            StoredCompatApiType::ImagesGenerations,
        ),
        ("openai-compatible-custom-json", StoredCompatApiType::CustomJson),
    ];
    for (id, expected) in cases {
        assert_eq!(
            get_openai_compatible_type(id, StoredCompatApiType::None),
            expected,
            "legacy bare id `{id}` must resolve to {expected:?}"
        );
    }
}

#[test]
fn legacy_suffixed_ids_anchor_on_the_type_segment() {
    let cases = [
        ("openai-compatible-responses-groq", StoredCompatApiType::Responses),
        ("openai-compatible-chat-team", StoredCompatApiType::Chat),
        ("openai-compatible-embeddings-2", StoredCompatApiType::Embeddings),
        (
            "openai-compatible-audio-transcriptions-prod",
            StoredCompatApiType::AudioTranscriptions,
        ),
        ("openai-compatible-audio-speech-eu", StoredCompatApiType::AudioSpeech),
        (
            "openai-compatible-images-generations-v2",
            StoredCompatApiType::ImagesGenerations,
        ),
        ("openai-compatible-custom-json-acme", StoredCompatApiType::CustomJson),
    ];
    for (id, expected) in cases {
        assert_eq!(
            get_openai_compatible_type(id, StoredCompatApiType::None),
            expected,
            "legacy suffixed id `{id}` must anchor on its type segment"
        );
    }
}

#[test]
fn anchored_suffix_never_flips_the_resolved_type() {
    // Upstream's trap: an operator-chosen suffix like `-chat-my-responses`
    // starts with `chat-`, so it must NOT flip to `responses` because the
    // match is anchored on the whole type segment.
    assert_eq!(
        get_openai_compatible_type("openai-compatible-chat-my-responses", StoredCompatApiType::None),
        StoredCompatApiType::Chat,
    );
    assert_eq!(
        get_openai_compatible_type("openai-compatible-chat-responses", StoredCompatApiType::None),
        StoredCompatApiType::Chat,
    );
    // `custom-json` is not hijacked by a shorter prefix either.
    assert_eq!(
        get_openai_compatible_type("openai-compatible-custom-json-only", StoredCompatApiType::None),
        StoredCompatApiType::CustomJson,
    );
}

#[test]
fn short_slug_id_honors_stored_type_and_defaults_to_chat() {
    // Short custom ids (`ew`) carry no type segment: a configured
    // apiType is the only signal and must win; unset means chat.
    // (Catalogue entries never reach this resolver as dynamic
    // registrations, so honoring `stored` cannot flip a native
    // provider's wire format.)
    for id in ["ew", "openai", "anthropic", "openrouter", "opencode-go"] {
        assert_eq!(
            get_openai_compatible_type(id, StoredCompatApiType::None),
            StoredCompatApiType::Chat,
            "unset apiType for `{id}` resolves to chat"
        );
        for stored in [
            StoredCompatApiType::Responses,
            StoredCompatApiType::Embeddings,
            StoredCompatApiType::CustomJson,
        ] {
            assert_eq!(get_openai_compatible_type(id, stored), stored);
        }
    }
}

#[test]
fn stored_type_wins_over_legacy_id_segment() {
    // A configured apiType beats whatever the legacy id segment suggests.
    assert_eq!(
        get_openai_compatible_type(
            "openai-compatible-responses",
            StoredCompatApiType::from_raw("embeddings")
        ),
        StoredCompatApiType::Embeddings,
    );
    assert_eq!(
        get_openai_compatible_type(
            "openai-compatible-embeddings",
            StoredCompatApiType::from_raw("custom-json")
        ),
        StoredCompatApiType::CustomJson,
    );
}

#[test]
fn registry_entry_carries_the_resolved_type() {
    let r = reg();
    for (raw, expected_format, expected_type) in [
        ("openai-responses", ProviderFormat::OpenAIResponses, StoredCompatApiType::Responses),
        ("responses", ProviderFormat::OpenAIResponses, StoredCompatApiType::Responses),
        ("chat", ProviderFormat::OpenAI, StoredCompatApiType::Chat),
        ("embeddings", ProviderFormat::OpenAI, StoredCompatApiType::Embeddings),
        (
            "audio-transcriptions",
            ProviderFormat::OpenAI,
            StoredCompatApiType::AudioTranscriptions,
        ),
        ("audio-speech", ProviderFormat::OpenAI, StoredCompatApiType::AudioSpeech),
        (
            "images-generations",
            ProviderFormat::OpenAI,
            StoredCompatApiType::ImagesGenerations,
        ),
        ("custom-json", ProviderFormat::OpenAI, StoredCompatApiType::CustomJson),
    ] {
        let id = format!("openai-compatible-type-{raw}");
        r.register_dynamic(&id, None, Some(raw.into()), None, vec![]);
        let entry = r.get(&id).unwrap();
        assert_eq!(entry.format, expected_format, "apiType `{raw}`");
        assert_eq!(entry.compatible_api_type, expected_type, "apiType `{raw}`");
    }
}

#[test]
fn legacy_id_form_sets_the_registry_type() {
    let r = reg();
    r.register_dynamic("openai-compatible-responses", None, None, None, vec![]);
    r.register_dynamic("openai-compatible-chat-team", None, None, None, vec![]);
    r.register_dynamic("openai-compatible-embeddings", None, None, None, vec![]);
    r.register_dynamic("openai-compatible-custom-json", None, None, None, vec![]);

    assert_eq!(
        r.get("openai-compatible-responses").unwrap().format,
        ProviderFormat::OpenAIResponses,
    );
    assert_eq!(
        r.get("openai-compatible-responses").unwrap().compatible_api_type,
        StoredCompatApiType::Responses,
    );
    assert_eq!(
        r.get("openai-compatible-chat-team").unwrap().compatible_api_type,
        StoredCompatApiType::Chat,
    );
    assert_eq!(
        r.get("openai-compatible-embeddings").unwrap().compatible_api_type,
        StoredCompatApiType::Embeddings,
    );
    assert_eq!(
        r.get("openai-compatible-custom-json").unwrap().compatible_api_type,
        StoredCompatApiType::CustomJson,
    );
}

#[test]
fn non_compatible_dynamic_registration_is_unaffected() {
    let r = reg();
    r.register_dynamic("anthropic-compatible-zai", None, Some("embeddings".into()), None, vec![]);
    let entry = r.get("anthropic-compatible-zai").unwrap();
    assert_eq!(entry.format, ProviderFormat::Claude);
    assert_eq!(entry.compatible_api_type, StoredCompatApiType::None);

    // Static providers keep no compatible type at all.
    assert_eq!(
        r.get("openai").unwrap().compatible_api_type,
        StoredCompatApiType::None,
    );
    assert_eq!(
        r.get("openrouter").unwrap().compatible_api_type,
        StoredCompatApiType::None,
    );
}
