//! Artificial Analysis quality status API for the dashboard.
//!
//! * `GET /v1/aa-quality/status` — opt-in state, snapshot freshness,
//!   daily request budget, scoring contract, and the attribution the
//!   dashboard must display. `?model=<id>` adds a match preview for one
//!   gateway model id (matched indices or an explicit neutral miss).
//!
//! Management-gated like `/v1/free-catalog`: it is an operator surface.
//! The operator's API key is never returned — only whether one is
//! configured. Reads never hit the network; refresh happens in the
//! background under the persisted daily cap (see `crate::aa_quality` and
//! `docs/aa-quality.md`).

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::aa_quality;
use crate::state::AppState;

/// Routes this module owns; merged in [`crate::server::build_router`].
pub fn router() -> axum::Router<Arc<AppState>> {
    use axum::routing::get;
    axum::Router::new().route("/v1/aa-quality/status", get(status))
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0)
}

/// Render the status document. Split from the handler so the contract
/// (attribution present, key absent, neutral miss explicit) is unit
/// testable without a server.
fn status_body(state: &AppState, model: Option<&str>) -> Value {
    let configured = state.config.aa_api_key.is_some();
    let snapshot = aa_quality::current();
    let budget = aa_quality::load_budget(&state.config.data_dir);
    let now = now_ms();

    let snapshot_json = match &snapshot {
        Some(snapshot) => json!({
            "present": true,
            "fetchedAtMs": snapshot.fetched_at_ms as u64,
            "ageSeconds": (now.saturating_sub(snapshot.fetched_at_ms) / 1000) as u64,
            "stale": snapshot.is_stale(now),
            "modelCount": snapshot.models.len(),
            "intelligenceIndexVersion": snapshot.intelligence_index_version,
            "tier": snapshot.tier,
            "totalPages": snapshot.total_pages,
            "truncated": snapshot.truncated,
        }),
        None => json!({
            "present": false,
            "fetchedAtMs": null,
            "ageSeconds": null,
            "stale": true,
            "modelCount": 0,
            "intelligenceIndexVersion": null,
            "tier": null,
            "totalPages": null,
            "truncated": false,
        }),
    };

    // Match preview only speaks when the feature is opted in: a snapshot
    // left on disk after the key is removed must not look live.
    let match_json = model.map(|model| {
        let matched = if configured {
            snapshot.as_ref().and_then(|snapshot| snapshot.lookup(model))
        } else {
            None
        };
        match matched {
            Some(matched) => json!({
                "model": model,
                "matched": true,
                "matchedKey": matched.matched_key,
                "names": matched.names,
                "slugs": matched.slugs,
                "intelligence": matched.quality.intelligence,
                "coding": matched.quality.coding,
                "agentic": matched.quality.agentic,
            }),
            None => json!({
                "model": model,
                "matched": false,
                "matchedKey": null,
                "names": [],
                "slugs": [],
                "intelligence": null,
                "coding": null,
                "agentic": null,
            }),
        }
    });

    json!({
        "schemaVersion": 1,
        // Opt-in state. `configured` is the only key-derived fact exposed.
        "configured": configured,
        "autoUpdate": state.config.aa_auto_update,
        "active": configured && aa_quality::is_active(),
        // Artificial Analysis requires visible attribution wherever its
        // data is displayed: render `text` linked to `url` next to any
        // index, score, or ranking derived from this snapshot.
        "attribution": {
            "required": true,
            "text": aa_quality::ATTRIBUTION_TEXT,
            "url": aa_quality::ATTRIBUTION_URL,
        },
        "snapshot": snapshot_json,
        "budget": {
            "requestsToday": aa_quality::requests_today(&state.config.data_dir),
            "dailyRequestCap": aa_quality::DAILY_REQUEST_CAP,
            "lastAttemptAtMs": (budget.last_attempt_ms > 0).then_some(budget.last_attempt_ms as u64),
            "lastError": budget.last_error,
        },
        // How the decision router consumes the indices, so the dashboard
        // can explain a ranking without duplicating constants.
        "scoring": {
            "strategy": "decision",
            "indexByRequest": {
                "code": "coding",
                "tools": "agentic",
                "codeAndTools": "mean(coding, agentic)",
                "general": "intelligence",
            },
            "neutralIndex": 30,
            "pointsPerIndexPoint": 0.8,
            "scoreRange": [-20, 30],
            "unmatched": "neutral (never penalised)",
            "reasonTokens": ["aa-quality", "aa-quality-low"],
        },
        "match": match_json,
    })
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    if let Err(error) = crate::server::auth::require_management(&state, &headers) {
        return error.into();
    }
    let model = params
        .get("model")
        .map(String::as_str)
        .filter(|model| !model.trim().is_empty());
    Json(status_body(&state, model)).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_carries_attribution_and_never_the_key() {
        let mut state = AppState::for_tests(Vec::new(), None);
        state.config.aa_api_key = Some("aa-test-key-that-must-not-leak".into());
        let body = status_body(&state, Some("glm-4.7-free"));
        let rendered = body.to_string();
        assert!(!rendered.contains("aa-test-key-that-must-not-leak"));
        assert_eq!(body["configured"], json!(true));
        assert_eq!(body["attribution"]["required"], json!(true));
        assert_eq!(
            body["attribution"]["text"],
            json!(aa_quality::ATTRIBUTION_TEXT)
        );
        assert_eq!(body["budget"]["dailyRequestCap"], json!(aa_quality::DAILY_REQUEST_CAP));
        assert_eq!(body["scoring"]["unmatched"], json!("neutral (never penalised)"));
        // No snapshot installed in this process state: explicit neutral miss.
        assert_eq!(body["match"]["matched"], json!(false));
        assert_eq!(body["match"]["intelligence"], Value::Null);
    }

    #[test]
    fn status_without_key_reports_unconfigured() {
        let state = AppState::for_tests(Vec::new(), None);
        let body = status_body(&state, None);
        assert_eq!(body["configured"], json!(false));
        assert_eq!(body["active"], json!(false));
        assert_eq!(body["match"], Value::Null);
    }
}
