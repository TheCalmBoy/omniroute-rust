//! Provider model-id prefix registry: catalogue-alias defaults route
//! (`cf/model`), operator overrides persist and replace the default,
//! collisions/reserved names are rejected, and the management API is
//! gated.

use omniroute_rust::router::combo::resolve_candidates;
use omniroute_rust::state::AppState;
use serde_json::{json, Value};
use std::sync::Arc;

async fn spawn(state: Arc<AppState>) -> String {
    let app = omniroute_rust::server::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    format!("http://{addr}")
}

fn row<'a>(v: &'a Value, provider: &str) -> &'a Value {
    v["prefixes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["provider"] == provider)
        .unwrap_or_else(|| panic!("no prefix row for {provider}: {v}"))
}

#[tokio::test]
async fn provider_prefix_registry_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // Management-gated both ways.
    let r = client
        .get(format!("{gw}/v1/provider-prefixes"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "prefix list unauthenticated");
    let r = client
        .put(format!("{gw}/v1/provider-prefixes"))
        .json(&json!({"provider": "cloudflare-ai", "prefix": "cloud"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401, "prefix write unauthenticated");

    // Defaults are the catalogue aliases the dashboard displays.
    let v: Value = mgmt(client.get(format!("{gw}/v1/provider-prefixes")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(row(&v, "cloudflare-ai")["prefix"], "cf");
    assert_eq!(row(&v, "cloudflare-ai")["defaultPrefix"], "cf");
    assert_eq!(row(&v, "cloudflare-ai")["custom"], false);
    assert_eq!(row(&v, "glm")["prefix"], "glm");

    // The displayed default actually routes, inner aggregator prefix kept.
    let parsed = state.parse_model("cf/GLM/glm-4.7-flash");
    assert_eq!(parsed.provider.as_deref(), Some("cloudflare-ai"));
    assert_eq!(parsed.model, "GLM/glm-4.7-flash");
    let cands = resolve_candidates(&state, "cf/glm-4.7-flash");
    assert_eq!(cands[0].provider, "cloudflare-ai");
    assert_eq!(cands[0].model, "glm-4.7-flash");
    // Pre-existing spellings keep their meaning.
    assert_eq!(
        state.parse_model("claude/claude-sonnet-4-5").provider.as_deref(),
        Some("anthropic")
    );
    assert_eq!(
        state.parse_model("glm/glm-4.7-flash").provider.as_deref(),
        Some("glm")
    );

    // Collisions and reserved names are rejected, nothing changes.
    for bad in ["glm", "anthropic", "claude", "auto", "combo", "Bad Prefix"] {
        let r = mgmt(client.put(format!("{gw}/v1/provider-prefixes")))
            .json(&json!({"provider": "cloudflare-ai", "prefix": bad}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "prefix {bad:?} must be rejected");
    }
    assert_eq!(state.provider_prefixes.prefix_for("cloudflare-ai"), "cf");

    // Custom prefix: routes immediately, replaces the default token.
    let v: Value = mgmt(client.put(format!("{gw}/v1/provider-prefixes")))
        .json(&json!({"provider": "cloudflare-ai", "prefix": "cloud"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(row(&v, "cloudflare-ai")["prefix"], "cloud");
    assert_eq!(row(&v, "cloudflare-ai")["custom"], true);
    let cands = resolve_candidates(&state, "cloud/glm-4.7-flash");
    assert_eq!(cands[0].provider, "cloudflare-ai");
    assert_eq!(state.parse_model("cf/glm-4.7-flash").provider, None);
    assert_eq!(
        state
            .parse_model("cloudflare-ai/glm-4.7-flash")
            .provider
            .as_deref(),
        Some("cloudflare-ai"),
        "canonical provider id always routes"
    );

    // Persisted: a fresh state over the same data dir keeps the override.
    let reloaded = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    assert_eq!(reloaded.provider_prefixes.prefix_for("cloudflare-ai"), "cloud");

    // Reset restores the catalogue default.
    let v: Value = mgmt(client.put(format!("{gw}/v1/provider-prefixes")))
        .json(&json!({"provider": "cloudflare-ai", "prefix": null}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(row(&v, "cloudflare-ai")["prefix"], "cf");
    assert_eq!(row(&v, "cloudflare-ai")["custom"], false);
    assert_eq!(
        state.parse_model("cf/glm-4.7-flash").provider.as_deref(),
        Some("cloudflare-ai")
    );
}

#[tokio::test]
async fn short_custom_provider_ids_and_legacy_migration_aliases() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // New custom provider: short slug id, protocol in custom_kind.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({
            "id": "conn-ew", "provider": "ew", "custom_kind": "openai",
            "name": "ew account", "api_key": "sk-test",
            "base_url": "http://127.0.0.1:9/v1", "allowInternal": true, "models": ["m1"],
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    let status = r.status();
    let v: Value = r.json().await.unwrap();
    assert_eq!(status, 201, "short custom create: {v}");
    assert_eq!(v["connection"]["provider"], "ew");
    assert_eq!(v["connection"]["customKind"], "openai");
    assert!(state.registry.contains("ew"));
    assert_eq!(state.parse_model("ew/m1").provider.as_deref(), Some("ew"));
    // The pre-short-id spelling still routes as a migration alias.
    assert_eq!(
        state.parse_model("openai-compatible-ew/m1").provider.as_deref(),
        Some("ew")
    );
    assert_eq!(state.resolve_provider_token("openai-compatible-ew"), "ew");

    // A slug shadowing a catalogue provider is refused.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({
            "id": "conn-bad", "provider": "openai", "custom_kind": "openai",
            "name": "bad", "base_url": "http://127.0.0.1:9/v1", "allowInternal": true,
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "catalogue slug collision rejected");

    // Legacy family id: default prefix is the short slug, both
    // spellings route to the stored id.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({
            "id": "conn-legacy", "provider": "openai-compatible-legacy",
            "name": "legacy account", "api_key": "sk-test",
            "base_url": "http://127.0.0.1:9/v1", "allowInternal": true, "models": ["m2"],
            "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "legacy custom create");
    assert_eq!(
        state.parse_model("legacy/m2").provider.as_deref(),
        Some("openai-compatible-legacy")
    );
    assert_eq!(
        state
            .parse_model("openai-compatible-legacy/m2")
            .provider
            .as_deref(),
        Some("openai-compatible-legacy")
    );

    // Prefix rows and the provider catalog show short prefixes and
    // capability tags (no serviceKinds anywhere).
    let v: Value = mgmt(client.get(format!("{gw}/v1/provider-prefixes")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(row(&v, "ew")["prefix"], "ew");
    assert_eq!(row(&v, "openai-compatible-legacy")["prefix"], "legacy");
    assert_eq!(row(&v, "openai-compatible-legacy")["defaultPrefix"], "legacy");

    let v: Value = mgmt(client.get(format!("{gw}/v1/provider-catalog")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cf = v["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "cloudflare-ai")
        .unwrap();
    assert!(cf.get("serviceKinds").is_none(), "serviceKinds replaced");
    let cf_tags: Vec<&str> = cf["capabilityTags"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t.as_str())
        .collect();
    for expected in ["llm", "voice", "embedding"] {
        assert!(cf_tags.contains(&expected), "cf tags {cf_tags:?}");
    }
    let node = v["compatibleNodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["id"] == "ew")
        .unwrap();
    assert_eq!(node["prefix"], "ew");
    assert_eq!(node["customKind"], "openai");
    assert!(node["capabilityTags"].is_array());
}

#[tokio::test]
async fn batch_import_inherits_custom_endpoint_and_mints_ids() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
    state.config.api_key = Some("test-key".into());
    let state = Arc::new(state);
    let gw = spawn(state.clone()).await;
    let client = reqwest::Client::new();
    let mgmt = |req: reqwest::RequestBuilder| req.bearer_auth("test-key");

    // The configured short-slug custom provider BatchAdd adds keys to.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections")))
        .json(&json!({
            "id": "conn-ew", "provider": "ew", "custom_kind": "openai",
            "name": "ew account", "api_key": "sk-first",
            "base_url": "http://127.0.0.1:9/v1", "allowInternal": true, "models": ["m1"],
            "hidden_models": ["m-hidden"], "enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201, "seed custom provider");

    // Exactly the BatchAdd payload: provider + name + key, no id, no
    // custom_kind, no base URL.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections/import")))
        .json(&json!({"connections": [
            {"provider": "ew", "name": "acct 1", "api_key": "sk-batch-1"},
            {"provider": "ew", "name": "acct 2", "api_key": "sk-batch-2"}
        ]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["imported"], 2, "{v}");
    assert_eq!(v["errors"].as_array().unwrap().len(), 0, "{v}");

    // Both keys survive as distinct accounts (no empty-id overwrite)
    // carrying the sibling endpoint, so they can actually route.
    let conns = state.provider_connections.all_unmasked();
    let batch: Vec<_> = conns.iter().filter(|c| c.name.starts_with("acct ")).collect();
    assert_eq!(batch.len(), 2, "both batch accounts stored");
    assert_ne!(batch[0].id, batch[1].id);
    for conn in &batch {
        assert!(!conn.id.is_empty());
        assert_eq!(conn.custom_kind.as_deref(), Some("openai"), "{}", conn.name);
        assert_eq!(conn.base_url.as_deref(), Some("http://127.0.0.1:9/v1"));
        assert_eq!(conn.hidden_models, ["m-hidden".to_string()]);
    }

    // The list echo agrees: no customKind: null on the batch accounts.
    let v: Value = mgmt(client.get(format!("{gw}/v1/provider-connections")))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rows = v["connections"].as_array().unwrap();
    for name in ["acct 1", "acct 2"] {
        let row = rows.iter().find(|r| r["name"] == name).unwrap();
        assert_eq!(row["customKind"], "openai", "{name}");
        assert_eq!(row["baseUrl"], "http://127.0.0.1:9/v1", "{name}");
    }

    // Explicit fields in an import entry still win over inheritance.
    let r = mgmt(client.post(format!("{gw}/v1/provider-connections/import")))
        .json(&json!({"connections": [{
            "provider": "ew", "name": "acct explicit", "api_key": "sk-batch-3",
            "customKind": "anthropic", "baseUrl": "http://127.0.0.1:10/v1", "allowInternal": true
        }]}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let explicit = state
        .provider_connections
        .all_unmasked()
        .into_iter()
        .find(|c| c.name == "acct explicit")
        .unwrap();
    assert_eq!(explicit.custom_kind.as_deref(), Some("anthropic"));
    assert_eq!(explicit.base_url.as_deref(), Some("http://127.0.0.1:10/v1"));
}
