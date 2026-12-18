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
        axum::serve(listener, app).await.unwrap();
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
