//! HTTP layer: axum router + handlers.

pub mod aa_quality_admin;
pub mod admin;
pub mod auth;
pub mod backup;
pub mod backup_admin;
pub mod model_aliases;
pub mod sqlite_import;
pub mod body;
pub mod provider_prefixes;
pub mod providers_admin;
pub mod proxies_admin;
pub mod combos_admin;
pub mod compression_preview;
pub mod capability_overrides;
pub mod capability_tags;
pub mod discovery_admin;
pub mod free_catalog_admin;
pub mod free_catalog_onboarding;
pub mod free_catalog_sync_admin;
pub mod quota_admin;
pub mod resilience_admin;
#[allow(dead_code)]
pub mod secret_detector;
pub mod secret_redaction;
pub mod security;
pub mod chat;
pub mod dashboard;
pub mod health;
pub mod mcp;
pub mod messages;
pub mod oauth_admin;
pub mod permissions;
pub mod misc;
pub mod models;
pub mod settings;
pub mod settings_store;

use crate::state::AppState;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post, put};
use axum::Router;
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, Any, CorsLayer};

/// Assemble the full gateway router.
pub fn build_router(state: Arc<AppState>) -> Router {
    // CORS and the CSRF guard share one origin classification
    // (`origin_trust`) so preflight can never promise what the
    // actual request then refuses. The lanes differ by trust, not
    // by allowlist: explicit origins (env/settings) may read and
    // mutate; loopback dev origins may read and may mutate only
    // with an explicit credential (Bearer/`x-api-key`), never on
    // the ambient session cookie; everything else gets no grant.
    let cors_state = state.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(
            move |origin: &axum::http::HeaderValue, parts: &axum::http::request::Parts| {
                origin
                    .to_str()
                    .ok()
                    .is_some_and(|origin| {
                        cors_origin_granted(&cors_state, origin, &parts.method, &parts.headers)
                    })
            },
        ))
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
            axum::http::Method::HEAD,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers(Any)
        .max_age(std::time::Duration::from_secs(3_600));
    // axum's built-in default (2 MiB) is far below a long agent context; see
    // `config::DEFAULT_MAX_BODY_BYTES`.
    let max_body_bytes = state.config.max_body_bytes;

    Router::new()
        // health
        .route("/healthz", get(health::healthz).head(health::healthz_head))
        .route("/readyz", get(health::readyz))
        .route("/livez", get(health::livez))
        .route("/api/health", get(health::api_health))
        .route("/api/health/ping", get(health::api_health_ping))
        // MCP read-only server (streamable-HTTP style, stateless, POST only;
        // management-gated inside the handler — see server::mcp)
        .route(
            "/mcp",
            post(mcp::mcp_post)
                .get(mcp::mcp_method_not_allowed)
                .delete(mcp::mcp_method_not_allowed),
        )
        // openai-compatible API
        .route("/v1", get(models::list))
        .route("/v1/chat/completions", post(chat::chat_completions))
        .route("/v1/completions", post(chat::completions))
        .route("/v1/messages", post(messages::messages))
        .route("/v1/messages/count_tokens", post(messages::count_tokens))
        .route("/v1/responses", post(chat::responses))
        .route("/v1/models", get(models::list))
        .route("/v1/models/{*id}", get(models::get_one))
        // Webhooks are not implemented (no delivery engine); answer an
        // honest 501 instead of the SPA/404 a client cannot act on.
        .route("/v1/webhooks", axum::routing::any(misc::webhooks_not_implemented))
        .route(
            "/v1/webhooks/{*path}",
            axum::routing::any(misc::webhooks_not_implemented),
        )
        // Compatibility with clients that append /v1/models to a /v1 base URL.
        .route("/v1/v1/models", get(models::list))
        .route("/v1/model-catalog/choices", get(models::catalog_choices))
        .route("/v1/embeddings", post(chat::passthrough_embeddings))
        .route("/v1/rerank", post(chat::passthrough_rerank))
        .route("/v1/moderations", post(chat::passthrough_moderations))
        // multimodal generation surfaces (single-provider passthrough)
        .route("/v1/images/generations", post(chat::passthrough_images_generations))
        .route("/v1/images/edits", post(chat::passthrough_images_edits))
        .route("/v1/images/variations", post(chat::passthrough_images_variations))
        .route("/v1/images/upscale", post(chat::passthrough_images_upscale))
        .route("/v1/videos", post(chat::passthrough_videos))
        .route("/v1/videos/generations", post(chat::passthrough_videos_generations))
        .route(
            "/v1/videos/{id}",
            get(chat::passthrough_videos_get).delete(chat::passthrough_videos_delete),
        )
        .route("/v1/videos/{id}/content", get(chat::passthrough_videos_content))
        .route("/v1/uploads", post(chat::passthrough_uploads_create))
        .route("/v1/uploads/{id}/parts", post(chat::passthrough_uploads_part))
        .route("/v1/uploads/{id}/complete", post(chat::passthrough_uploads_complete))
        .route("/v1/uploads/{id}/cancel", post(chat::passthrough_uploads_cancel))
        .route("/v1/music/generations", post(chat::passthrough_music_generations))
        .route("/v1/search", post(chat::passthrough_search))
        .route("/v1/audio/transcriptions", post(chat::passthrough_audio_transcriptions))
        .route("/v1/audio/translations", post(chat::passthrough_audio_translations))
        .route("/v1/audio/speech", post(chat::passthrough_audio_speech))
        .route("/v1/speech-to-text", post(chat::passthrough_speech_to_text))
        .route("/v1/text-to-speech", post(chat::passthrough_text_to_speech))
        .route("/v1/ocr", post(chat::passthrough_ocr))
        .route("/v1/files", post(chat::passthrough_files).get(chat::passthrough_files_list))
        .route("/v1/files/{id}", get(chat::passthrough_files_get).delete(chat::passthrough_files_delete))
        .route("/v1/files/{id}/content", get(chat::passthrough_files_content))
        .route("/v1/batches", post(chat::passthrough_batches))
        .route("/v1/batches", get(chat::passthrough_batches_list))
        .route("/v1/batches/{id}", get(chat::passthrough_batches_get))
        .route("/v1/batches/{id}/cancel", post(chat::passthrough_batches_cancel))
        // management-ish read endpoints
        .route("/v1/providers", get(models::providers))
        .route("/v1/quotas", get(models::quotas))
        .route("/v1/quota", get(models::quotas))
        .route("/v1/combos", get(models::combos))
        .route("/v1/auth/login", post(admin::login))
        .route("/v1/auth/logout", post(admin::logout))
        .route("/v1/auth/change-password", post(admin::change_password))
        .route("/v1/auth/me", get(admin::me))
        // secret redaction backend (Eli's security panel, PRs #93/#94):
        // management-gated inside the handlers
        .route(
            "/v1/security/secret-redaction",
            get(secret_redaction::get_config).put(secret_redaction::put_config),
        )
        .route(
            "/v1/security/secret-redaction/vault/unlock",
            post(secret_redaction::unlock_vault),
        )
        .route(
            "/v1/security/secret-redaction/vault/lock",
            post(secret_redaction::lock_vault),
        )
        .route(
            "/v1/security/secret-redaction/vault/rekey",
            post(secret_redaction::rekey_vault),
        )
        .route("/v1/api-keys", get(admin::api_keys_list))
        .route("/v1/api-keys", post(admin::api_keys_create))
        .route("/v1/api-keys/{id}", axum::routing::patch(admin::api_keys_update))
        .route("/v1/api-keys/{id}", delete(admin::api_keys_revoke))
        .route("/v1/api-keys/{id}/rotate", post(admin::api_keys_rotate))
        .route("/v1/api-keys/{id}/reveal", post(admin::api_keys_reveal))
        .route("/v1/provider-connections", get(admin::provider_connections_list))
        .route("/v1/provider-connections", post(admin::provider_connections_create))
        .route("/v1/provider-connections/{id}", axum::routing::patch(admin::provider_connections_update))
        .route("/v1/provider-connections/{id}", delete(admin::provider_connections_delete))
        .route("/v1/provider-connections/{id}/test", post(admin::provider_connections_test))
        .route("/v1/provider-connections/{id}/sync-models", post(admin::provider_connections_sync_models))
        .route("/v1/provider-connections/{id}/models", get(admin::provider_connections_models))
        .route("/v1/provider-connections/{id}/models/{*model}", delete(admin::provider_connection_model_delete))
        // OAuth sign-in (authorization-code + PKCE): start/complete/status
        // are management-gated in the handlers; the callback is the
        // provider's browser redirect, gated by single-use state.
        .route("/v1/oauth/start", post(oauth_admin::oauth_start))
        .route("/v1/oauth/complete", post(oauth_admin::oauth_complete))
        .route("/v1/oauth/status", get(oauth_admin::oauth_status))
        .route("/v1/oauth/callback", get(oauth_admin::oauth_callback))
        .route("/v1/provider-catalog", get(dashboard::provider_catalog))
        .route("/v1/providers/test-batch", post(dashboard::providers_test_batch))
        .route("/v1/free-tiers", get(dashboard::free_tiers))
        .route("/v1/provider-connections/test-all", post(dashboard::provider_connections_test_all))
        .route("/v1/provider-connections/import", post(dashboard::provider_connections_import))
        .route(
            "/v1/provider-connections/reorder",
            post(admin::provider_connections_reorder),
        )
        .route(
            "/v1/provider-connections/batch-models-visibility",
            post(admin::provider_connections_batch_models_visibility),
        )
        .route("/v1/compression", get(models::compression_config))
        .route("/v1/compression", post(models::compression_config_update))
        .route(
            "/v1/compression/preview",
            post(compression_preview::compression_preview),
        )
        .route("/v1/model-catalog", get(models::model_catalog))
        .route("/v1/model-catalog/refresh", post(models::model_catalog_refresh))
        .route("/v1/opencode-free", get(models::opencode_free_status))
        .route("/v1/opencode-free/refresh", post(models::opencode_free_refresh))
        .route("/v1/opencode-usage", get(models::opencode_usage))
        .route("/v1/opencode-usage/refresh", post(models::opencode_usage_refresh))
        .route("/v1/account-quotas", get(models::account_quotas))
        .route("/v1/stats", get(dashboard::stats))
        .route("/v1/logs", get(dashboard::logs))
        .route("/v1/settings", get(models::settings))
        .route("/v1/discovery/candidates", get(discovery_admin::candidates))
        .route("/v1/discovery/probe", post(discovery_admin::probe))
        .route("/v1/settings", post(settings::replace_settings))
        .route("/v1/settings", axum::routing::patch(settings::patch_settings))
        .route("/v1/settings/document", get(settings::settings_document))
        .route("/v1/stats/providers", get(dashboard::stats_providers))
        .route("/v1/usage/analytics", get(dashboard::usage_analytics))
        .route("/v1/combo-health", get(dashboard::combo_health))
        .route("/v1/combos/managed", get(dashboard::combos_managed))
        .route("/v1/combos/managed", post(dashboard::combos_upsert))
        .route("/v1/combos/managed/{id}", axum::routing::patch(dashboard::combos_patch))
        .route("/v1/combos/managed/{id}", delete(dashboard::combos_delete))
        .route("/v1/combo-presets", get(dashboard::combo_presets))
        .route("/v1/combo-studio", get(dashboard::combo_studio))
        .route("/v1/routing/trace", get(dashboard::routing_trace))
        .route("/v1/embedded-services", get(dashboard::embedded_services))
        .route("/v1/quota-share", get(dashboard::quota_share))
        .route("/v1/cache/health", get(dashboard::cache_health))
        .route("/v1/history", get(dashboard::history))
        .route("/v1/endpoints", get(dashboard::endpoints_overview))
        .route("/v1/settings/custom-system-prompt", post(dashboard::custom_system_prompt_set))
        .route("/v1/provider-quotas", get(dashboard::provider_quotas))
        .route("/v1/provider-quotas/{provider}", post(dashboard::provider_quotas_upsert))
        .route("/v1/audit", get(dashboard::audit))
        .route("/v1/audit/export", get(dashboard::audit_export))
        .route("/v1/logs/export", get(dashboard::logs_export))
        // backup & restore. The module owns its own `Router` (already carrying
        // `Arc<AppState>`) so the auth split stays next to the handlers.
        .merge(backup_admin::router())
        .route("/v1/admin/service/restart", post(admin::service_restart))
        .route("/v1/admin/service/stop", post(admin::service_stop))
        .route("/v1/admin/service/stop-token", post(admin::service_stop_token))
        // embedded web dashboard + PWA shell
        .route("/dashboard", get(dashboard::index))
        .route("/dashboard/{*path}", get(dashboard::asset))
        // Upstream puts Home at `/home`; keep that path working so the
        // dashboard's own links and deep links agree.
        .route("/home", get(dashboard::index))
        .route("/", get(dashboard::root_redirect))
        .route("/v1/combos/test", post(misc::combos_test))
        // per-connection probe + header/timeout sidecar; the module owns its
        // own `Router` so the routes stay next to the handlers.
        .merge(providers_admin::router())
        // proxy registry, per-provider assignment and the global upstream
        // chain; the module owns its own `Router` so the routes sit next to
        // the handlers that enforce `require_management`.
        .merge(proxies_admin::router())
        // quota emulator control plane (limits document, live usage, counter
        // reset); own `Router` for the same `require_management` reason.
        .merge(quota_admin::router())
        // resilience control surface (cooldowns / model-cooldowns / reset)
        // and model capability overrides; own Routers for the same
        // `require_management` reason.
        .merge(resilience_admin::router())
        .merge(capability_overrides::router())
        .merge(provider_prefixes::router())
        .merge(model_aliases::router())
        // free-provider catalog read API (baseline + overlay/local merge);
        // own Router for the same `require_management` reason.
        .merge(free_catalog_admin::router())
        .merge(free_catalog_onboarding::router())
        .merge(free_catalog_sync_admin::router())
        // Artificial Analysis quality status (opt-in decision-router data);
        // own Router for the same `require_management` reason.
        .merge(aa_quality_admin::router())
        .fallback(misc::not_found)
        .method_not_allowed_fallback(misc::method_not_allowed)
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .layer(axum::Extension(body::MaxBodyBytes(max_body_bytes)))
        .layer(cors)
        // Host/CSRF is OUTER relative to inference auth: the Host
        // allowlist and cookie stripping must run before any
        // credential is judged, and the inference 401 must pass back
        // through the guard that stamps security headers (it used to
        // bypass them entirely).
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            central_permission_gate,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            host_and_csrf_guard,
        ))
        .layer(axum::middleware::from_fn(request_id))
        .layer(axum::middleware::from_fn(vary_accept_encoding))
        .with_state(state)
}

async fn vary_accept_encoding(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let path = req.uri().path().to_string();
    let mut response = next.run(req).await;
    let encoded = response
        .headers()
        .contains_key(axum::http::header::CONTENT_ENCODING);
    if encoded || path == "/" || path.starts_with("/dashboard") || path.starts_with("/v1/models") {
        let headers = response.headers_mut();
        // CORS appends its own Vary value; merge every value into
        // one so caches (and readers of the first value) see all.
        let existing = headers
            .get_all(axum::http::header::VARY)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(", ");
        let mut tokens: Vec<String> = Vec::new();
        for token in existing.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if !tokens.iter().any(|t| t.eq_ignore_ascii_case(token)) {
                tokens.push(token.to_string());
            }
        }
        if !tokens.iter().any(|t| t.eq_ignore_ascii_case("accept-encoding")) {
            tokens.push("Accept-Encoding".to_string());
        }
        if let Ok(value) = tokens.join(", ").parse() {
            headers.insert(axum::http::header::VARY, value);
        }
    }
    response
}

/// Correlation id for one inbound request, stored in extensions and
/// in the `CURRENT_REQUEST_ID` task-local (so `ApiError` bodies adopt
/// it instead of minting a second id), and echoed as `x-request-id`. An inbound id is
/// honoured only in a conservative shape (bounded, printable token
/// characters) so it is safe to log and reflect; anything else is
/// replaced with a fresh id. `traceparent` is echoed when it has
/// the W3C shape, so a caller's trace survives the gateway hop.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

fn valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

fn valid_traceparent(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == 4
        && parts[0].len() == 2
        && parts[1].len() == 32
        && parts[2].len() == 16
        && parts[3].len() == 2
        && parts
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_hexdigit()))
}

async fn request_id(
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let id = req
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| valid_request_id(v))
        .map(str::to_string)
        .unwrap_or_else(crate::errors::new_request_id);
    let traceparent = req
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .filter(|v| valid_traceparent(v))
        .map(str::to_string);
    req.extensions_mut().insert(RequestId(id.clone()));
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let started = std::time::Instant::now();
    let mut response = crate::errors::CURRENT_REQUEST_ID
        .scope(id.clone(), next.run(req))
        .await;
    // A handler-set id (ApiError mints one its body carries) wins over
    // the middleware id, so header and body stay correlated.
    if !response.headers().contains_key("x-request-id") {
        if let Ok(value) = id.parse() {
            response.headers_mut().insert("x-request-id", value);
        }
    }
    if let Some(traceparent) = traceparent {
        if !response.headers().contains_key("traceparent") {
            if let Ok(value) = traceparent.parse() {
                response.headers_mut().insert("traceparent", value);
            }
        }
    }
    // Access log: visible at the default `info` level for anything an
    // operator would ask about (mutations, inference, failures), but
    // dashboard/health polling GETs stay at debug so a stock install
    // does not journal a line every few seconds forever. For streams
    // latency_ms is time-to-headers; the pump outlives this line.
    let status = response.status().as_u16();
    let poll = method == axum::http::Method::GET
        && status < 400
        && (path == "/healthz"
            || path == "/livez"
            || path == "/readyz"
            || path.starts_with("/api/health")
            || path.starts_with("/dashboard"));
    if poll {
        tracing::debug!(
            request_id = %id,
            %method,
            path = %crate::sanitize_log_field(&path),
            status,
            latency_ms = started.elapsed().as_millis() as u64,
            "request complete"
        );
    } else {
        tracing::info!(
            request_id = %id,
            %method,
            path = %crate::sanitize_log_field(&path),
            status,
            latency_ms = started.elapsed().as_millis() as u64,
            "request complete"
        );
    }
    response
}

/// DNS-rebinding + CSRF guard.
///
/// Host allowlist: every request carrying a `Host` must name a
/// loopback host, a private/link-local IP literal (only on a
/// non-loopback bind), the bind host, an `OMNIROUTE_ALLOWED_HOSTS`
/// entry, or an explicitly CORS-allowlisted origin's host. A
/// syntactic Bearer header does not skip it: a rebound page can
/// attach one, then log in with the default password.
///
/// Origin trust is classified once (`origin_trust`) and shared by
/// CORS and this guard, with lane-specific decisions:
///
/// - same-origin: the dashboard; reads and mutations pass.
/// - explicit allowlist (`OMNIROUTE_CORS_ALLOWED_ORIGINS` or
///   dashboard Settings): operator consent; reads and mutations
///   pass, including on the session cookie.
/// - loopback dev origin (`localhost`/127.0.0.0/8/`::1`/
///   `*.localhost`, any port — a local dev front-end or the Tauri
///   shell origin): CORS reads pass; a mutation passes only with
///   an explicit credential (`Authorization`/`x-api-key`, which a
///   cross-origin page cannot attach without a passing preflight
///   and cannot know unless the client supplied it), and the
///   session cookie is stripped so ambient auth never rides along
///   behind a merely-present credential header. A cookie-only or
///   unauthenticated mutation from a dev origin is refused: any
///   local web app could otherwise ride the operator session.
/// - any other origin: no CORS grant, mutations refused.
///
/// No-Origin clients (curl, SDKs) are unaffected — unless the
/// browser itself attests `Sec-Fetch-Site: cross-site`, which is
/// refused for mutations even without an `Origin`: a cross-site
/// form/fetch that suppressed Origin is still cross-site.
///
/// How much an `Origin` is trusted, shared by CORS and CSRF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginTrust {
    /// Listed in `OMNIROUTE_CORS_ALLOWED_ORIGINS` or Settings.
    Explicit,
    /// Loopback dev origin, not explicitly listed.
    LocalDev,
    Other,
}

fn origin_trust(state: &Arc<AppState>, normalized_origin: &str) -> OriginTrust {
    if state.config.cors_allowed_origins.iter().any(|o| o == normalized_origin)
        || state
            .settings
            .read()
            .map(|doc| {
                doc.security
                    .cors_allowed_origins
                    .iter()
                    .any(|o| o == normalized_origin)
            })
            .unwrap_or(false)
    {
        OriginTrust::Explicit
    } else if crate::server::settings::is_local_dev_origin(normalized_origin) {
        OriginTrust::LocalDev
    } else {
        OriginTrust::Other
    }
}

fn has_explicit_credential(headers: &axum::http::HeaderMap) -> bool {
    ["authorization", "x-api-key"].iter().any(|name| {
        headers
            .get(*name)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| !v.trim().is_empty())
    })
}

/// The CORS grant decision, mirroring the CSRF lane rules so a
/// preflight never promises a mutation the guard then refuses:
/// explicit origins always; local dev origins for reads, for
/// preflights that will carry an explicit credential, and for
/// actual credentialed requests; nothing else.
fn cors_origin_granted(
    state: &Arc<AppState>,
    origin: &str,
    method: &axum::http::Method,
    headers: &axum::http::HeaderMap,
) -> bool {
    let Some(normalized) = crate::server::settings::normalize_cors_origin(origin) else {
        return false;
    };
    match origin_trust(state, &normalized) {
        OriginTrust::Explicit => true,
        OriginTrust::Other => false,
        OriginTrust::LocalDev => {
            if matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD) {
                return true;
            }
            if *method == axum::http::Method::OPTIONS {
                // Preflight: grant only what the actual request
                // would be allowed to do — a read, or a mutation
                // carrying an explicit credential header.
                let requested_method = headers
                    .get("access-control-request-method")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_uppercase();
                if matches!(requested_method.as_str(), "GET" | "HEAD") {
                    return true;
                }
                return headers
                    .get("access-control-request-headers")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|list| {
                        list.split(',').any(|h| {
                            matches!(
                                h.trim().to_ascii_lowercase().as_str(),
                                "authorization" | "x-api-key"
                            )
                        })
                    });
            }
            has_explicit_credential(headers)
        }
    }
}

/// Inference auth from headers BEFORE the body extractor buffers
/// anything: `ApiBytes` extraction ran before handler auth, so an
/// unauthenticated client could make the gateway buffer up to the
/// body cap (and gzip-decode it) before being refused. Handlers keep
/// their own `auth::require` (same verdict); this only moves the
/// refusal earlier for body-carrying inference routes.
/// Central permission gate (see `permissions`): every action is
/// declared in one table with who may call it and what effects it
/// can have; undeclared API actions are denied by default. Dynamic
/// effect gates (internal-touching routing, spend widening, secret
/// downgrade) remain in handlers, declared in the table.
async fn central_permission_gate(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let path = req.uri().path().to_string();
    if let Err(e) = permissions::enforce(&state, req.method(), &path, req.headers()) {
        // Same envelope rule as the handlers: an Anthropic-funnel
        // auth refusal must not arrive in OpenAI shape just because
        // the gate runs before the handler.
        return e.into_response_for(crate::format::detect_format_from_endpoint(&path));
    }
    next.run(req).await
}

/// Stamp the security headers (and `Cache-Control: no-store` for
/// credentialed management reads) on a response. Applied to guard
/// early-returns too: a 400/403 from the guard itself previously
/// carried none of them.
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' 'unsafe-hashes' 'sha256-NYIL2FL+pDWJc1NmS3P0/RiakI/tJL9G/uOVUsBRYNg=' 'sha256-+GocPgf9Rx4EgSoCBDOvbs8L/mzo7zPJOyn6Q/rhcOo=' 'sha256-9gOBGqEQINNDuds+tkXbNzih6klbz+KeCyxEj4KRLeM='; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self'; font-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'";

fn finalize_guard_response(
    mut resp: axum::response::Response,
    method: &axum::http::Method,
    path: &str,
    credentialed: bool,
) -> axum::response::Response {
    let h = resp.headers_mut();
    h.entry(axum::http::header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(axum::http::HeaderValue::from_static("nosniff"));
    h.entry(axum::http::header::X_FRAME_OPTIONS)
        .or_insert(axum::http::HeaderValue::from_static("DENY"));
    h.entry(axum::http::header::REFERRER_POLICY)
        .or_insert(axum::http::HeaderValue::from_static("no-referrer"));
    h.entry(axum::http::header::CONTENT_SECURITY_POLICY)
        .or_insert(axum::http::HeaderValue::from_static(CONTENT_SECURITY_POLICY));
    // Authenticated management reads (settings, keys, logs, quotas…)
    // must never sit in a browser/proxy cache: a shared machine or a
    // later logout would otherwise keep serving them. Override, not
    // or_insert: a handler's weaker private/max-age value (the
    // dashboard cached_json shape) must not defeat this.
    if credentialed
        && matches!(*method, axum::http::Method::GET | axum::http::Method::HEAD)
        && (path.starts_with("/v1/") || path == "/mcp")
    {
        h.insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    resp
}

async fn host_and_csrf_guard(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    mut req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let credentialed = has_explicit_credential(req.headers())
        || req
            .headers()
            .get(axum::http::header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|c| c.contains("omniroute_session="));
    let finish = |resp: axum::response::Response| {
        finalize_guard_response(resp, &method, &path, credentialed)
    };
    // Duplicated Host/Origin are ambiguous (first-value wins in
    // `get`, a proxy may judge the other): refuse, don't guess.
    if req.headers().get_all(axum::http::header::HOST).iter().count() > 1
        || req.headers().get_all(axum::http::header::ORIGIN).iter().count() > 1
    {
        return finish(
            crate::errors::ApiError::new(400, "duplicate Host or Origin header").into_response(),
        );
    }
    let headers = req.headers();
    let host_raw = headers
        .get(axum::http::header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let host = host_raw.as_deref().map(normalize_host);
    // Host allowlist applies to EVERY request carrying a Host, Bearer or
    // not: a syntactic `Authorization: Bearer x` from a DNS-rebinding page
    // must not skip it (that page then logs in with the default password
    // and reads the token). API clients on arbitrary hostnames use
    // OMNIROUTE_ALLOWED_HOSTS.
    let mutating_req = !matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD | axum::http::Method::OPTIONS
    );
    if host_raw.is_none()
        && (mutating_req || credentialed || req.uri().path().starts_with("/v1/auth/"))
    {
        // Missing Host must not skip the allowlist on login,
        // mutations, or any credentialed request (a cookie/Bearer
        // GET without Host previously sailed past the guard).
        return finish(crate::errors::ApiError::new(400, "missing Host header").into_response());
    }
    if let Some(host) = host.as_deref() {
        if !host_allowed(&state, host, host_raw.as_deref()) {
            tracing::warn!(host = %crate::sanitize_log_field(host), "rejected request with non-allowlisted Host header");
            return finish(
                crate::errors::ApiError::new(
                    403,
                    "host not allowed: set OMNIROUTE_ALLOWED_HOSTS to accept this hostname",
                )
                .into_response(),
            );
        }
    }
    let mutating = mutating_req;
    if mutating {
        // Browser-attested cross-site fetch metadata: refuse even
        // when Origin is absent (a form/fetch that suppressed it is
        // still cross-site). With an Origin present, the trust
        // lanes below decide: an explicitly allowlisted origin and
        // a credentialed loopback-dev origin are legitimately
        // cross-site, a cookie-only one is not.
        let sec_fetch_cross_site = req
            .headers()
            .get("sec-fetch-site")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("cross-site"));
        let origin = req
            .headers()
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        match origin.as_deref() {
            None => {
                if sec_fetch_cross_site {
                    tracing::warn!("rejected cross-site state-changing request without Origin (Sec-Fetch-Site)");
                    return finish(
                        crate::errors::ApiError::new(
                            403,
                            "cross-site state-changing request refused (Sec-Fetch-Site: cross-site without Origin)",
                        )
                        .into_response(),
                    );
                }
            }
            Some(origin) => {
                // Exact authority match (host AND port): a different
                // local service on another port is a different
                // origin and must not ride the session cookie.
                let (origin_scheme, origin_authority) = match origin.split_once("://") {
                    Some((scheme, rest)) => (
                        scheme.to_ascii_lowercase(),
                        Some(rest.split('/').next().unwrap_or(rest).to_ascii_lowercase()),
                    ),
                    None => (String::new(), None),
                };
                // Effective scheme: direct serving is http; https
                // only via a trusted proxy's X-Forwarded-Proto. An
                // https Origin against a plain-http request is a
                // different origin.
                let peer = req
                    .extensions()
                    .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                    .map(|ci| ci.0);
                let effective_scheme = peer
                    .and_then(|peer| {
                        crate::server::auth::forwarded_proto(
                            peer,
                            req.headers(),
                            &state.config.trusted_proxies,
                        )
                    })
                    .unwrap_or_else(|| "http".to_string());
                let forwarded_authority = peer
                    .and_then(|peer| {
                        crate::server::auth::forwarded_host(
                            peer,
                            req.headers(),
                            &state.config.trusted_proxies,
                        )
                    })
                    .filter(|authority| {
                        host_allowed(&state, &normalize_host(authority), Some(authority))
                    });
                let effective_authority = forwarded_authority
                    .or_else(|| host_raw.as_deref().map(|h| h.to_ascii_lowercase()));
                let same_origin = origin_authority.is_some()
                    && origin_scheme == effective_scheme
                    && origin_authority.as_deref() == effective_authority.as_deref();
                let trust = crate::server::settings::normalize_cors_origin(origin)
                    .map(|normalized| origin_trust(&state, &normalized))
                    .unwrap_or(OriginTrust::Other);
                let explicit_credential = has_explicit_credential(req.headers());
                let allowed = if same_origin {
                    // Same-origin attested cross-site is
                    // contradictory metadata; fail closed.
                    !sec_fetch_cross_site
                } else {
                    match trust {
                        OriginTrust::Explicit => true,
                        // Loopback dev / Tauri origin: explicit
                        // credential only, never the ambient cookie.
                        OriginTrust::LocalDev => explicit_credential,
                        OriginTrust::Other => false,
                    }
                };
                if !allowed {
                    tracing::warn!(origin, "rejected cross-origin state-changing request (CSRF guard)");
                    return finish(
                        crate::errors::ApiError::new(
                            403,
                            "cross-origin state-changing request refused: if this origin is your client, allow it via OMNIROUTE_CORS_ALLOWED_ORIGINS or dashboard Settings (Security)",
                        )
                        .into_response(),
                    );
                }
                if !same_origin && trust == OriginTrust::LocalDev {
                    // The explicit credential is judged alone: strip
                    // the session cookie so a merely-present (even
                    // invalid or under-privileged) credential header
                    // cannot let ambient auth ride behind it.
                    req.headers_mut().remove(axum::http::header::COOKIE);
                }
            }
        }
    }
    // Attribute any audit() call in the handler to this request's
    // credential class and TCP peer. Peer IP only: forwarded-for
    // headers are caller-forgeable and would poison the trail.
    let actor = auth::actor_label(&state, req.headers());
    let ip = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|info| crate::normalize_ip(info.0.ip()).to_string())
        .unwrap_or_default();
    let resp = crate::state::AUDIT_ACTOR
        .scope((actor, ip), next.run(req))
        .await;
    finish(resp)
}

/// `example.com:20129` / `[::1]:20129` → bare lowercase host.
fn normalize_host(raw: &str) -> String {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('[') {
        return rest.split(']').next().unwrap_or(rest).to_ascii_lowercase();
    }
    raw.rsplit_once(':')
        .filter(|(_, port)| !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()))
        .map(|(host, _)| host)
        .unwrap_or(raw)
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub(crate) fn host_allowed(state: &Arc<AppState>, host: &str, host_raw: Option<&str>) -> bool {
    if host == "localhost" {
        return true;
    }
    let bind = normalize_host(&state.config.host);
    let bind_is_loopback = crate::is_loopback_bind_host(&state.config.host);
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        // One loopback definition at the Host layer too:
        // `[::ffff:127.0.0.1]` and `127.0.0.2` are loopback hosts,
        // and a mapped private literal is judged as its IPv4 form.
        let ip = crate::normalize_ip(ip);
        if ip.is_loopback() {
            return true;
        }
        // Private/link-local literals only when the operator exposed the
        // gateway beyond loopback (LAN bind) or bound that exact address:
        // a loopback-only gateway reached via a private Host arrived
        // through something the operator did not configure.
        let private = match ip {
            std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => {
                (v6.segments()[0] & 0xffc0) == 0xfe80
                    || (v6.segments()[0] & 0xfe00) == 0xfc00
            }
        };
        return private && (!bind_is_loopback || bind == host);
    }
    if bind == host {
        return true;
    }
    // Port-aware allowlist: an entry with a port matches only that port
    // (request port, else the configured listen port); a bare entry
    // matches any port. `*.example` matches subdomains, not the apex.
    let request_port = host_raw.and_then(|raw| {
        let raw = raw.trim();
        let rest = raw.strip_prefix('[').and_then(|r| r.split_once(']').map(|(_, p)| p));
        let port_str = match rest {
            Some(p) => p.strip_prefix(':'),
            None => raw.rsplit_once(':').map(|(_, p)| p),
        };
        port_str.and_then(|p| p.parse::<u16>().ok())
    });
    let listed = |entry: &str| {
        let entry = entry.trim().to_ascii_lowercase();
        let (entry_host, entry_port) = match entry.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
                (normalize_host(h), p.parse::<u16>().ok())
            }
            _ => (normalize_host(&entry), None),
        };
        if let Some(port) = entry_port {
            if request_port.unwrap_or(state.config.port) != port {
                return false;
            }
        }
        entry_host == host
            || entry_host
                .strip_prefix("*.")
                .is_some_and(|suffix| host.ends_with(&format!(".{suffix}")))
    };
    if state.config.allowed_hosts.iter().any(|e| listed(e)) {
        return true;
    }
    let cors_host = |origin: &str| {
        origin
            .split("://")
            .nth(1)
            .map(|rest| normalize_host(rest.split('/').next().unwrap_or(rest)))
            .is_some_and(|h| h == host)
    };
    state.config.cors_allowed_origins.iter().any(|o| cors_host(o))
        || state
            .settings
            .read()
            .map(|doc| doc.security.cors_allowed_origins.iter().any(|o| cors_host(o)))
            .unwrap_or(false)
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[test]
    fn normalize_host_strips_port_and_brackets() {
        assert_eq!(normalize_host("Example.COM:20129"), "example.com");
        assert_eq!(normalize_host("[::1]:20129"), "::1");
        assert_eq!(normalize_host("localhost"), "localhost");
        assert_eq!(normalize_host("host.example."), "host.example");
    }

    #[test]
    fn host_allowlist_admits_local_and_listed_rejects_rebinding_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = dir.path().to_path_buf();
        config.allowed_hosts = vec!["gw.example.com".into(), "*.home.example".into()];
        let state = Arc::new(AppState::build(config));
        for ok in [
            "localhost",
            "127.0.0.1",
            "127.0.0.2",
            "::1",
            "::ffff:127.0.0.1",
            "gw.example.com",
            "nas.home.example",
        ] {
            assert!(host_allowed(&state, ok, Some(ok)), "{ok} must be allowed");
        }
        for bad in ["evil.example", "8.8.8.8", "home.example", "gw.example.com.evil.example", "192.168.1.20", "10.0.0.5", "x.localhost"] {
            assert!(!host_allowed(&state, bad, Some(bad)), "{bad} must be rejected");
        }
    }

    #[test]
    fn host_allowlist_port_entry_and_lan_bind() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::config::Config::default();
        config.data_dir = dir.path().to_path_buf();
        config.host = "0.0.0.0".into();
        config.allowed_hosts = vec!["gw.example.com:8443".into()];
        let state = Arc::new(AppState::build(config));
        assert!(host_allowed(&state, "192.168.1.20", Some("192.168.1.20:20129")));
        assert!(host_allowed(&state, "gw.example.com", Some("gw.example.com:8443")));
        assert!(!host_allowed(&state, "gw.example.com", Some("gw.example.com:20129")));
    }

    #[test]
    fn cors_grant_mirrors_csrf_lanes() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            data_dir: dir.path().to_path_buf(),
            cors_allowed_origins: vec!["https://app.example.com".into()],
            ..Default::default()
        };
        let state = Arc::new(AppState::build(config));
        let headers = |pairs: &[(&str, &str)]| {
            let mut headers = axum::http::HeaderMap::new();
            for (name, value) in pairs {
                headers.insert(
                    axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                    value.parse().unwrap(),
                );
            }
            headers
        };
        use axum::http::Method;
        // Explicit origin: every lane.
        assert!(cors_origin_granted(&state, "https://app.example.com", &Method::POST, &headers(&[])));
        // Loopback dev: reads yes; credentialed mutation yes;
        // cookie-only mutation preflight no (the guard would 403).
        assert!(cors_origin_granted(&state, "http://localhost:5173", &Method::GET, &headers(&[])));
        assert!(cors_origin_granted(&state, "http://tauri.localhost", &Method::GET, &headers(&[])));
        assert!(cors_origin_granted(
            &state, "http://localhost:5173", &Method::OPTIONS,
            &headers(&[("access-control-request-method", "POST"), ("access-control-request-headers", "authorization, content-type")]),
        ));
        assert!(!cors_origin_granted(
            &state, "http://localhost:5173", &Method::OPTIONS,
            &headers(&[("access-control-request-method", "POST"), ("access-control-request-headers", "content-type")]),
        ));
        assert!(cors_origin_granted(
            &state, "http://127.0.0.1:5173", &Method::POST,
            &headers(&[("authorization", "Bearer key")]),
        ));
        assert!(!cors_origin_granted(
            &state, "http://127.0.0.1:5173", &Method::POST,
            &headers(&[("cookie", "omniroute_session=x")]),
        ));
        // Other origins: nothing, credential or not.
        assert!(!cors_origin_granted(&state, "https://evil.example", &Method::GET, &headers(&[])));
        assert!(!cors_origin_granted(
            &state, "https://evil.example", &Method::POST,
            &headers(&[("authorization", "Bearer key")]),
        ));
        assert_eq!(origin_trust(&state, "http://localhost:5173"), OriginTrust::LocalDev);
        assert_eq!(origin_trust(&state, "https://app.example.com"), OriginTrust::Explicit);
    }

    #[test]
    fn host_allowlist_mapped_private_only_on_lan_bind() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            data_dir: dir.path().to_path_buf(),
            host: "::".into(),
            ..Default::default()
        };
        let state = Arc::new(AppState::build(config));
        assert!(host_allowed(&state, "::ffff:192.168.1.20", Some("[::ffff:192.168.1.20]:20129")));
        assert!(host_allowed(&state, "127.0.0.2", Some("127.0.0.2:20129")));
    }
}

#[cfg(test)]
mod guard_response_tests {
    use super::*;
    use tower::ServiceExt as _;

    fn app() -> (tempfile::TempDir, Router, String) {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::config::Config {
            data_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        let state = Arc::new(AppState::build(config));
        let token = state.auth.login("CHANGEME").unwrap();
        (dir, build_router(state), token)
    }

    #[test]
    fn csp_hashes_pin_the_inline_dashboard_scripts() {
        use base64::Engine as _;
        use sha2::Digest as _;
        assert!(!CONTENT_SECURITY_POLICY.contains("script-src 'self' 'unsafe-inline'"));
        let html = include_str!("dashboard_assets/index.html");
        let mut rest = html;
        let mut inline = 0;
        while let Some(start) = rest.find("<script") {
            let after = &rest[start..];
            let Some(open_end) = after.find('>') else { break };
            let tag = &after[..open_end];
            let body_start = open_end + 1;
            let Some(close) = after[body_start..].find("</script>") else { break };
            let body = &after[body_start..body_start + close];
            if !tag.contains("src=") {
                inline += 1;
                let hash = base64::engine::general_purpose::STANDARD
                    .encode(sha2::Sha256::digest(body.as_bytes()));
                assert!(
                    CONTENT_SECURITY_POLICY.contains(&format!("'sha256-{hash}'")),
                    "inline script hash {hash} missing from CSP; update CONTENT_SECURITY_POLICY with the dashboard change"
                );
            }
            rest = &after[body_start + close..];
        }
        assert_eq!(inline, 2);
        let reload = base64::engine::general_purpose::STANDARD
            .encode(sha2::Sha256::digest(b"location.reload()"));
        assert!(CONTENT_SECURITY_POLICY.contains(&format!("'sha256-{reload}'")));
        assert!(CONTENT_SECURITY_POLICY.contains("'unsafe-hashes'"));
    }

    fn assert_security_headers(resp: &axum::response::Response) {
        assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
        assert_eq!(resp.headers()["x-frame-options"], "DENY");
        assert_eq!(resp.headers()["referrer-policy"], "no-referrer");
        assert!(resp.headers().contains_key("content-security-policy"));
    }

    #[tokio::test]
    async fn inference_401_carries_security_headers() {
        let (_dir, app, _token) = app();
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/v1/chat/completions")
                    .header("host", "127.0.0.1")
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 401);
        assert_security_headers(&resp);
    }

    #[tokio::test]
    async fn dashboard_asset_vary_survives_cors_and_serves_brotli() {
        let (_dir, app, _token) = app();
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/dashboard/app.js")
                    .header("host", "127.0.0.1")
                    .header("origin", "http://127.0.0.1:5173")
                    .header("accept-encoding", "br")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-encoding"], "br");
        let vary = resp.headers()["vary"].to_str().unwrap().to_ascii_lowercase();
        assert!(vary.contains("accept-encoding"), "vary: {vary}");
        assert!(vary.contains("origin"), "vary: {vary}");
    }

    #[tokio::test]
    async fn credentialed_management_get_is_no_store() {
        let (_dir, app, token) = app();
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/v1/auth/me")
                    .header("host", "127.0.0.1")
                    .header("cookie", format!("omniroute_session={token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_security_headers(&resp);
        // Uncredentialed read: no forced no-store.
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/v1/auth/me")
                    .header("host", "127.0.0.1")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(!resp.headers().contains_key("cache-control"));
    }

    #[test]
    fn credentialed_get_overrides_weaker_cache_control() {
        // cached_json's private/max-age must not defeat no-store.
        let resp = axum::response::Response::builder()
            .header("cache-control", "private, max-age=5")
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = finalize_guard_response(resp, &axum::http::Method::GET, "/v1/history", true);
        assert_eq!(resp.headers()["cache-control"], "no-store");
    }

    #[tokio::test]
    async fn host_allowlist_applies_with_cookie_and_missing_host() {
        let (_dir, app, token) = app();
        let cookie = format!("omniroute_session={token}");
        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri("/v1/auth/me")
                    .header("host", "evil.example")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 403);
        assert_security_headers(&resp);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        // No Host at all + cookie: must not skip the allowlist.
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/v1/auth/me")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 400);
        assert_security_headers(&resp);
    }

    #[tokio::test]
    async fn api_key_create_secret_response_is_no_store() {
        // Create returns the full secret like reveal/rotate, but as a
        // POST it is outside the guard's credentialed-GET no-store.
        let (_dir, app, token) = app();
        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/v1/api-keys")
                    .header("host", "127.0.0.1")
                    .header("content-type", "application/json")
                    .header("cookie", format!("omniroute_session={token}"))
                    .body(axum::body::Body::from(r#"{"name":"sibling"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 201);
        assert_eq!(resp.headers()["cache-control"], "no-store");
        assert_security_headers(&resp);
    }
}
