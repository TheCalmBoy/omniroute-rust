//! Health endpoints (parity: `/healthz`, `/readyz`, `/livez`,
//! `/api/health(/ping)` in `src/app/healthz/route.ts`).
//!
//! Identity contract (for the Tauri shell, see
//! `catchup/TAURI-HEALTH-CONTRACT.md`): a bare 200 on `/healthz` proves
//! only that *something* is listening on the port. Every health response
//! therefore also carries identity headers, and `/healthz` returns a JSON
//! identity payload when the caller asks for JSON:
//!
//! ```http
//! GET /healthz HTTP/1.1
//! Accept: application/json
//!
//! HTTP/1.1 200 OK
//! x-omniroute-service: omniroute-rust
//! x-omniroute-version: 1.2.3
//! x-omniroute-instance-id: <uuid, stable for the life of the process>
//!
//! {"ok":true,"status":"ok","service":"omniroute-rust",
//!  "version":"1.2.3","instance_id":"<same uuid>"}
//! ```
//!
//! Backward compatibility: without `Accept: application/json` the body is
//! still exactly `ok\n`, so existing status-code/body probes (systemd,
//! `omniroute status`, older shells) keep working unchanged; they may
//! additionally verify the identity headers. `instance_id` is minted once
//! per process, so a changed value means the gateway restarted (or a
//! different process now owns the port).

use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::sync::{Arc, OnceLock};

/// Stable service name reported in health identity payloads/headers.
/// The shell must compare this exactly; do not rename casually.
pub const SERVICE: &str = "omniroute-rust";

/// Per-process instance id: minted on first use, stable until exit.
pub fn instance_id() -> &'static str {
    static INSTANCE_ID: OnceLock<String> = OnceLock::new();
    INSTANCE_ID.get_or_init(|| uuid::Uuid::new_v4().to_string())
}

fn identity_headers() -> HeaderMap {
    let mut headers = no_store(HeaderMap::new());
    headers.insert("x-omniroute-service", HeaderValue::from_static(SERVICE));
    headers.insert(
        "x-omniroute-version",
        HeaderValue::from_static(crate::VERSION),
    );
    headers.insert(
        "x-omniroute-build",
        HeaderValue::from_static(crate::BUILD_ID),
    );
    if let Ok(v) = HeaderValue::from_str(instance_id()) {
        headers.insert("x-omniroute-instance-id", v);
    }
    headers
}

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|accept| {
            accept.split(',').any(|part| {
                let mut params = part.split(';');
                let mime_ok = params
                    .next()
                    .map(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
                    .unwrap_or(false);
                // `application/json;q=0` explicitly refuses JSON.
                let refused = params.any(|param| {
                    param
                        .trim()
                        .strip_prefix("q=")
                        .and_then(|q| q.trim().parse::<f32>().ok())
                        .is_some_and(|q| q <= 0.0)
                });
                mime_ok && !refused
            })
        })
        .unwrap_or(false)
}

fn no_store(mut headers: HeaderMap) -> HeaderMap {
    // Health answers must never be served from a cache/SW: a cached
    // "ok" during an outage is a false all-clear.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    headers
}

fn identity_json(status: &str) -> serde_json::Value {
    json!({
        "ok": true,
        "status": status,
        "service": SERVICE,
        "version": crate::VERSION,
        "build": crate::BUILD_ID,
        "instance_id": instance_id(),
    })
}

/// `GET /healthz` → `ok\n` (200), or the JSON identity payload when
/// `Accept: application/json`. Identity headers always. Liveness
/// only: the process is up and answering; readiness is `/readyz`.
pub async fn healthz(headers: HeaderMap) -> Response {
    if wants_json(&headers) {
        (StatusCode::OK, identity_headers(), axum::Json(identity_json("ok"))).into_response()
    } else {
        (StatusCode::OK, identity_headers(), "ok\n").into_response()
    }
}

/// Readiness verdict from writer health: a disabled history writer
/// means durable history/audit cannot persist, so the gateway is not
/// ready to take traffic whose record would vanish. The JSONL
/// fallback and dropped records are degraded, not unready — serving
/// continues and the payload says so. Provider count never gates:
/// a fresh install with no keys is ready to be configured.
fn readiness(backend: &str, dropped: u64) -> (bool, bool) {
    let ready = backend != "disabled";
    let degraded = backend == "jsonl" || dropped > 0;
    (ready, degraded)
}

/// The one readiness verdict every health endpoint shares: writer
/// health plus data-dir writability plus auth/key store load errors.
/// A corrupt store is not ready (login/inference would fail closed
/// while probes stayed green); degraded-but-serving stays 200.
fn full_readiness(state: &AppState) -> (bool, bool, bool, bool) {
    let writer = state.history_stats();
    let (mut ready, mut degraded) = readiness(writer.backend, writer.dropped);
    let data_dir_ok = std::fs::metadata(&state.config.data_dir)
        .is_ok_and(|m| m.is_dir() && !m.permissions().readonly());
    let store_error = state.auth.load_error().is_some() || state.api_keys.load_error().is_some();
    if !data_dir_ok || store_error {
        ready = false;
        degraded = true;
    }
    (ready, degraded, data_dir_ok, store_error)
}

/// `GET /readyz` → readiness, distinct from `/healthz` liveness:
/// 200 `ok\n` when ready (JSON checks payload on request), 503 when
/// a dependency the gateway needs is down (history writer disabled).
pub async fn readyz(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let writer = state.history_stats();
    let (ready, degraded, data_dir_ok, store_error) = full_readiness(&state);
    let (writer_ready, writer_degraded) = readiness(writer.backend, writer.dropped);
    let status = if ready { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    if wants_json(&headers) {
        let mut body = identity_json(if ready { "ready" } else { "not_ready" });
        body["ok"] = json!(ready);
        body["ready"] = json!(ready);
        body["degraded"] = json!(degraded);
        body["checks"] = json!({
            "history_writer": {
                "backend": writer.backend,
                "written": writer.written,
                "dropped": writer.dropped,
                // Per-check fields describe their own check: a corrupt
                // auth store must not make the writer report unhealthy.
                "healthy": writer_ready,
                "degraded": writer_degraded,
            },
            "data_dir": { "present_writable": data_dir_ok },
            "stores": { "load_error": store_error },
        });
        (status, identity_headers(), axum::Json(body)).into_response()
    } else if ready {
        (status, identity_headers(), "ok\n").into_response()
    } else {
        (status, identity_headers(), "not ready\n").into_response()
    }
}

/// `HEAD /healthz` → 200 empty, identity headers present.
pub async fn healthz_head() -> Response {
    (StatusCode::OK, identity_headers()).into_response()
}

/// `GET /livez` → process liveness, always `ok\n` (200) + identity headers.
pub async fn livez() -> Response {
    (StatusCode::OK, identity_headers(), "ok\n").into_response()
}

/// `GET /api/health` → JSON status (identity fields are additive).
/// Same verdict as `/readyz`: a supervisor polling this documented
/// path must not get a false all-clear during an outage.
pub async fn api_health(State(state): State<Arc<AppState>>) -> Response {
    let writer = state.history_stats();
    let (ready, degraded, _, _) = full_readiness(&state);
    let mut body = identity_json(if ready { "healthy" } else { "not_ready" });
    body["ok"] = json!(ready);
    body["ready"] = json!(ready);
    body["degraded"] = json!(degraded);
    // Same history-writer verdict /readyz carries: a supervisor
    // polling this path must see dropped records, not just a
    // degraded flag with no cause.
    body["history_writer"] = json!({
        "backend": writer.backend,
        "written": writer.written,
        "dropped": writer.dropped,
        "degraded": writer.backend == "jsonl" || writer.dropped > 0,
    });
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (status, identity_headers(), axum::Json(body)).into_response()
}

/// `GET /api/health/ping` → store-readiness probe: pong only when the
/// history store is persisting (same verdict as `/readyz`).
pub async fn api_health_ping(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let writer = state.history_stats();
    let (ready, degraded, _, _) = full_readiness(&state);
    let status = if ready { StatusCode::OK } else { StatusCode::SERVICE_UNAVAILABLE };
    (
        status,
        no_store(HeaderMap::new()),
        axum::Json(json!({
            "ok": ready,
            "pong": ready,
            "degraded": degraded,
            "history_backend": writer.backend,
            "history_dropped": writer.dropped,
        })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accept(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn json_only_when_explicitly_accepted() {
        assert!(wants_json(&accept("application/json")));
        assert!(wants_json(&accept("text/html, application/json;q=0.9")));
        assert!(wants_json(&accept("Application/JSON; charset=utf-8")));
        // Default probes (curl/reqwest/browsers/systemd) keep `ok\n`.
        assert!(!wants_json(&accept("*/*")));
        assert!(!wants_json(&accept("application/json;q=0")));
        assert!(wants_json(&accept("application/json;q=0.5")));
        assert!(!wants_json(&accept("text/html,application/xhtml+xml")));
        assert!(!wants_json(&HeaderMap::new()));
    }

    #[test]
    fn readiness_gates_on_writer_not_providers() {
        assert_eq!(readiness("sqlite", 0), (true, false));
        assert_eq!(readiness("sqlite", 3), (true, true), "drops degrade, not unready");
        assert_eq!(readiness("jsonl", 0), (true, true), "fallback serves, degraded");
        assert_eq!(readiness("disabled", 0), (false, false));
    }

    #[test]
    fn instance_id_is_stable_and_uuid_shaped() {
        let a = instance_id();
        assert_eq!(a, instance_id());
        assert!(uuid::Uuid::parse_str(a).is_ok(), "{a}");
    }

    #[test]
    fn identity_payload_and_headers_agree() {
        let body = identity_json("ok");
        assert_eq!(body["ok"], true);
        assert_eq!(body["service"], SERVICE);
        assert_eq!(body["version"], crate::VERSION);
        assert_eq!(body["instance_id"], instance_id());
        let headers = identity_headers();
        assert_eq!(headers["x-omniroute-service"], SERVICE);
        assert_eq!(headers["x-omniroute-version"], crate::VERSION);
        assert_eq!(headers["x-omniroute-build"], crate::BUILD_ID);
        assert_eq!(headers["x-omniroute-instance-id"], instance_id());
    }
}
