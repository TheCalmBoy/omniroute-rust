//! Misc handlers: catch-all 404 (JSON, never HTML) and combo test replay.

use crate::errors::ApiError;
use crate::router::combo;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use serde_json::{json, Value};
use std::sync::Arc;

/// Catch-all: unknown /v1/* & /api/* → OpenAI-shaped JSON 404
/// (parity: catch-all `route.ts`, `unknown_route`).
pub async fn not_found(uri: axum::http::Uri) -> axum::response::Response {
    ApiError::not_found_unknown_route(uri.path())
        .into_response_for(crate::format::detect_format_from_endpoint(uri.path()))
}

/// Wrong method on a known route: axum's default is a bare empty 405,
/// which JSON clients cannot parse and agent harnesses read as a dead
/// gateway. Render the same error envelope as every other refusal, in the
/// inbound API's shape.
pub async fn method_not_allowed(
    method: axum::http::Method,
    uri: axum::http::Uri,
) -> axum::response::Response {
    ApiError::new(405, format!("method {method} is not allowed for {}", uri.path()))
        .into_response_for(crate::format::detect_format_from_endpoint(uri.path()))
}

/// Webhooks have no delivery engine in this gateway. A 501 with a
/// stable code is the honest stub; the dashboard/docs claim no more.
pub async fn webhooks_not_implemented() -> axum::response::Response {
    let mut e = ApiError::new(
        501,
        "webhooks are not implemented: this gateway has no webhook delivery engine",
    );
    e.code = "not_implemented".into();
    e.into_response()
}

/// Hard bounds on one combo-test execute run. Candidates × sibling
/// accounts is otherwise unbounded (a 1024-step combo over many accounts),
/// and each probe is a real upstream request: cap the total number of
/// probes, cap each probe, and cap the whole run — the timeout drops the
/// in-flight probe future, cancelling it server-side instead of letting
/// it run to the upstream's own request timeout.
const MAX_COMBO_TEST_PROBES: usize = 64;
const COMBO_TEST_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const COMBO_TEST_PROBE_BUDGET: std::time::Duration = std::time::Duration::from_secs(120);

enum ProbeGate {
    /// Run one probe, cancelling it after this long.
    Allowed(std::time::Duration),
    CapReached,
    DeadlineExceeded,
}

fn probe_gate(probes_done: usize, elapsed: std::time::Duration) -> ProbeGate {
    if probes_done >= MAX_COMBO_TEST_PROBES {
        return ProbeGate::CapReached;
    }
    let Some(remaining) = COMBO_TEST_PROBE_BUDGET.checked_sub(elapsed) else {
        return ProbeGate::DeadlineExceeded;
    };
    if remaining.is_zero() {
        return ProbeGate::DeadlineExceeded;
    }
    ProbeGate::Allowed(remaining.min(COMBO_TEST_PROBE_TIMEOUT))
}

fn probe_gate_detail(gate: &ProbeGate) -> String {
    match gate {
        ProbeGate::Allowed(_) => String::new(),
        ProbeGate::CapReached => format!(
            "combo test probe cap reached ({MAX_COMBO_TEST_PROBES} probes); not probed"
        ),
        ProbeGate::DeadlineExceeded => format!(
            "combo test probe budget exhausted ({}s); not probed",
            COMBO_TEST_PROBE_BUDGET.as_secs()
        ),
    }
}

/// Display chain for one combo preview: every candidate judged
/// against the caller's one roster snapshot, so candidates sharing
/// a provider share the pool clone instead of re-cloning it (and
/// re-walking the registry for the config credential) per
/// candidate. Live gates still judge fresh per candidate. The
/// probe loop deliberately does not use this: probes spend real
/// quota over time, so each probed candidate re-judges fresh.
fn preview_chain(
    state: &AppState,
    candidates: &[combo::Candidate],
    snapshot: &combo::CandidateTruthSnapshot,
) -> Vec<Value> {
    candidates
        .iter()
        .map(|c| {
            let truth = combo::candidate_truth_in(state, c, snapshot);
            let skip_reason = truth.skip_reason();
            json!({
                "provider": c.provider,
                "model": c.model,
                "combo": c.combo,
                "position": c.position,
                // Positional step metadata: duplicate targets differ only
                // here, so the chain must carry it to stay readable.
                "label": c.label,
                "weight": c.weight,
                "hidden": c.hidden,
                "quotaOnly": c.quota_only,
                "pinnedConnectionId": c.pinned_connection_id,
                "allowedConnectionIds": c.allowed_connection_ids,
                "available": skip_reason.is_none(),
                "modelBanned": truth.lanes.iter().any(|lane| {
                    lane.components.iter().any(|comp| comp.reason == "model-banned")
                }),
                "skipReason": skip_reason,
            })
        })
        .collect()
}

/// `POST /v1/combos/test` — resolve a combo candidate chain. With
/// `{"execute":true}` it also sends a one-token probe to every model in the
/// resolved combo (the dashboard's Test button); without it this remains a
/// cheap dry-run used by auto-combo duplication.
///
/// Two shapes: `{"model": "<saved combo or model>"}` resolves what is
/// stored, and `{"combo": {…unsaved editor definition…}}` dry-runs edits
/// that have not been saved yet (validated exactly like a save, including
/// unknown-field rejection, but nothing is persisted and no round-robin
/// cursor moves). Both answer with per-candidate `skipReason` and
/// per-step `skipReasons`, plus the combo's effective `runtime` config.
pub async fn combos_test(
    State(state): State<Arc<AppState>>,
    _headers: HeaderMap,
    bytes: Bytes,
) -> axum::response::Response {
    // This endpoint is a dashboard dry-run, not an inference request. The
    // original dashboard calls it with its management session; keep master
    // and admin API keys valid through the same management policy.
    if let Err(e) = crate::server::auth::require_management(&state, &_headers) {
        return e.into();
    }
    let body: Value = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => return ApiError::new(400, format!("invalid JSON body: {e}")).into(),
    };
    let execute = body
        .get("execute")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // Unsaved editor definition, when present, wins over `model`: it is
    // the chain the operator is looking at, saved or not.
    let unsaved = match body.get("combo") {
        Some(value) => {
            let unknown = crate::server::combos_admin::unknown_combo_fields(value);
            if !unknown.is_empty() {
                return ApiError::new(
                    400,
                    format!(
                        "unknown combo field(s): {} (the gateway does not honour them; remove them instead of saving a control that does nothing)",
                        unknown.join(", ")
                    ),
                )
                .into();
            }
            let mut value = value.clone();
            if let Err(message) =
                crate::server::combos_admin::canonicalize_combo_aliases(&mut value)
            {
                return ApiError::new(400, message).into();
            }
            let combo_def: crate::server::combos_admin::ManagedCombo =
                match serde_json::from_value(value) {
                    Ok(c) => c,
                    Err(e) => {
                        return ApiError::new(400, format!("invalid combo: {e}")).into();
                    }
                };
            if let Err(message) = crate::server::combos_admin::validate_combo(&combo_def) {
                return ApiError::new(400, message).into();
            }
            if let Err(message) = crate::server::combos_admin::validate_combo_pins(
                &combo_def,
                |pin| {
                    state
                        .provider_connections
                        .get(pin)
                        .map(|connection| connection.provider)
                },
                |provider| state.registry.contains(provider),
            ) {
                return ApiError::new(400, message).into();
            }
            Some(combo_def)
        }
        None => None,
    };
    let model_owned;
    let model = match (&unsaved, body.get("model").and_then(|m| m.as_str())) {
        (Some(combo_def), _) => {
            model_owned = combo_def.name.clone();
            model_owned.as_str()
        }
        (None, Some(model)) => model,
        (None, None) => {
            return ApiError::new(400, "missing required field: model (or combo)").into();
        }
    };
    // Test cascade is a preview for saved combos too: resolving must not
    // advance round-robin cursors or roll random strategies, or merely
    // looking at the chain changes where the next real request starts.
    // The guard is thread-local, so it covers only this synchronous
    // resolution and is dropped before any probe is awaited.
    let candidates = {
        let _preview = combo::PreviewGuard::enter();
        match &unsaved {
            Some(combo_def) => combo::resolve_unsaved_combo(&state, combo_def),
            None => combo::resolve_candidates(&state, model),
        }
    };
    // Effective runtime config + per-step skip reasons. For a saved model
    // that is not a combo there is no step list; candidates still carry
    // their own skipReason below.
    let saved_def = unsaved.clone().or_else(|| {
        state
            .combos
            .list()
            .into_iter()
            .find(|c| c.name == model.strip_prefix("combo/").unwrap_or(model))
    });
    let runtime = match &unsaved {
        Some(combo_def) => combo_def.runtime_config(),
        None => combo::combo_runtime_config(&state, model),
    };
    let skip_reasons: Vec<Value> = saved_def
        .as_ref()
        .map(|combo_def| {
            combo::combo_step_skip_reasons(&state, combo_def, &candidates)
                .into_iter()
                .map(|skip| json!({"step": skip.step, "target": skip.target, "reason": skip.reason}))
                .collect()
        })
        .unwrap_or_default();
    // One roster snapshot for the display chain only, scoped so it
    // drops before any probe is awaited; the probe loop below
    // re-judges each candidate fresh.
    let mut chain: Vec<Value> = {
        let truth_snapshot = combo::CandidateTruthSnapshot::new();
        preview_chain(&state, &candidates, &truth_snapshot)
    };
    let mut probes_used = 0usize;
    if execute {
        let probe_started = std::time::Instant::now();
        // A provider can hold several connections (one per account), and each
        // account carries its own upstream budget. Probing only the first one
        // reports an exhausted account as a broken provider while a sibling
        // still serves, so every eligible connection is tried and the first
        // success speaks for the provider. Eligible means dispatch-eligible:
        // the step's pin/subset restriction applies exactly as at dispatch,
        // so a probe never burns quota on an account the step forbids, and
        // an account whose quota gate is closed is skipped, not probed.
        let connections = state.provider_connections.all_unmasked();
        for (candidate, result) in candidates.iter().zip(chain.iter_mut()) {
            if candidate.quota_only {
                // Held in reserve until an earlier candidate exhausts
                // quota; probing it now would spend the reserve the
                // operator parked.
                result["tested"] = json!(false);
                result["ok"] = json!(false);
                result["skipped"] = json!(true);
                result["detail"] =
                    json!("quota-only fallback held until an earlier candidate exhausts quota");
                result["attempts"] = json!([]);
                continue;
            }
            // Probe lanes are lane truth's lanes: pin/subset,
            // designated free-lane accounts (either alias) and
            // mode fences apply exactly as at dispatch — an
            // undesignated paid sibling is never probed for a
            // free-lane step.
            let truth = combo::candidate_truth(&state, candidate);
            let mut siblings: Vec<_> = connections
                .iter()
                .filter(|c| {
                    c.enabled
                        && truth
                            .lanes
                            .iter()
                            .any(|lane| lane.lane.connection_id.as_deref() == Some(c.id.as_str()))
                })
                .cloned()
                .collect();
            siblings.dedup_by(|a, b| a.id == b.id);
            // How many accounts may serve this step: the synthetic
            // fallback below is a single probe, not an account to rotate over.
            let accounts = siblings.len();
            if truth.lanes.is_empty() {
                // No dispatch lane: the probe reports lane truth's
                // skip instead of substituting an account outside
                // the pin/subset/designated fence.
                result["tested"] = json!(false);
                result["ok"] = json!(false);
                result["skipped"] = json!(true);
                result["accountsAvailable"] = json!(0);
                result["detail"] = json!(
                    combo::candidate_skip_reason(&state, candidate)
                        .unwrap_or_else(|| "no eligible connection for this step".to_string())
                );
                result["attempts"] = json!([]);
                continue;
            }
            let gate = probe_gate(probes_used, probe_started.elapsed());
            if !matches!(gate, ProbeGate::Allowed(_)) {
                result["tested"] = json!(false);
                result["ok"] = json!(false);
                result["skipped"] = json!(true);
                result["accountsAvailable"] = json!(accounts);
                result["detail"] = json!(probe_gate_detail(&gate));
                result["attempts"] = json!([]);
                continue;
            }
            if siblings.is_empty()
                && truth
                    .lanes
                    .iter()
                    .any(|lane| lane.lane.connection_id.is_none())
            {
                // No managed account: the synthetic probe represents
                // the config/env credential — or, on a free lane,
                // the anonymous credential, never a paid config key.
                let anonymous_free = truth
                    .lanes
                    .iter()
                    .any(|lane| lane.lane.free_bucket.is_some());
                siblings.push(crate::server::providers_admin::ProviderConnection {
                    free_lane_account: anonymous_free,
            custom_kind: None,
                    oauth: Default::default(),
                    id: format!("probe-{}", candidate.provider),
                    provider: candidate.provider.clone(),
                    name: candidate.provider.clone(),
                    api_key: if anonymous_free {
                        Some(crate::opencode_free::ANONYMOUS_KEY.to_string())
                    } else {
                        state.api_key_for(&candidate.provider)
                    },
                    base_url: state.base_url_for(&state.registry, &candidate.provider),
                    api_type: None,
                    force_responses_upstream: None,
                    chat_path: None,
                    search_provider: None,
                    account_id: None,
                    proxy_url: None,
                    model_list: vec![candidate.model.clone()],
                    synced_models: Vec::new(),
                    model_metadata: std::collections::HashMap::new(),
                    synced_at_ms: 0,
                    hidden_models: Vec::new(),
                    enabled: true,
                    priority: None,
                    created_at_ms: 0,
                    requires_plain_string_content: false,
                    // Inherit the config credential's explicit opt-in;
                    // absent stays gated (synthetic probes never
                    // self-authorize an internal dial).
                    allow_internal: state
                        .config
                        .credentials
                        .get(&candidate.provider)
                        .and_then(|c| c.allow_internal),
                    allow_internal_inferred: false,
                    allow_internal_token_url: false,
                });
            }
            // Moving to a sibling mirrors routing's own retry rule; anything
            // else fails the same way on every account and stops the walk.
            let mut attempts: Vec<Value> = Vec::with_capacity(siblings.len());
            let mut winner: Option<(String, u64, String)> = None;
            let mut probed = 0usize;
            for stale in &siblings {
                // Re-read stored rows per sibling (synthetic unmanaged
                // probes have no stored row and gate as constructed).
                let fresh = state.provider_connections.get(&stale.id);
                let connection = fresh.as_ref().unwrap_or(stale);
                // Admin-tier gate first, then the literal-internal
                // opt-in gate every caller owes (same pair as
                // test-all/test-batch): a combo probe must not dial
                // an internal base the row never opted into,
                // operator included. Synthetic unmanaged probes
                // gate as constructed (no opt-in).
                let skip_detail = if crate::server::admin::internal_connection_probe_gate(
                    &state,
                    &_headers,
                    connection,
                )
                .is_err()
                {
                    Some(
                        "internal provider connection not probed for an admin API key"
                            .to_string(),
                    )
                } else if let Err(e) =
                    crate::server::admin::literal_internal_base_dial_gate(&state, connection)
                {
                    Some(e.message)
                } else {
                    None
                };
                if let Some(detail) = skip_detail {
                    attempts.push(json!({
                        "connectionId": connection.id,
                        "connection": connection.name,
                        "ok": false,
                        "skipped": true,
                        "latency_ms": 0,
                        "detail": detail,
                    }));
                    continue;
                }
                // Lane-truth gate first: a hard-blocked or merely
                // queueable lane is skipped with its truth reason,
                // never probed over its cap/budget/ban. A soft-only
                // lane may be probed — proving recovery is the
                // point of a test probe.
                let lane_truth = truth
                    .lanes
                    .iter()
                    .filter(|lane| {
                        lane.lane.connection_id.as_deref() == Some(connection.id.as_str())
                            || (accounts == 0 && lane.lane.connection_id.is_none())
                    })
                    .min_by_key(|lane| (!lane.serviceable(), lane.freeing_key()));
                if let Some(lane_truth) = lane_truth {
                    if lane_truth.hard_blocked() || lane_truth.queueable_only() {
                        attempts.push(json!({
                            "connectionId": connection.id,
                            "connection": connection.name,
                            "ok": false,
                            "skipped": true,
                            "latency_ms": 0,
                            "detail": format!(
                                "{}; not probed",
                                truth
                                    .skip_reason()
                                    .unwrap_or_else(|| "lane unavailable".to_string())
                            ),
                        }));
                        continue;
                    }
                }
                // Re-check per sibling: the cap/deadline can land
                // mid-candidate, and remaining siblings must not probe.
                let timeout = match probe_gate(probes_used, probe_started.elapsed()) {
                    ProbeGate::Allowed(timeout) => timeout,
                    gate => {
                        attempts.push(json!({
                            "connectionId": connection.id,
                            "connection": connection.name,
                            "ok": false,
                            "skipped": true,
                            "latency_ms": 0,
                            "detail": probe_gate_detail(&gate),
                        }));
                        break;
                    }
                };
                probed += 1;
                probes_used += 1;
                let (ok, latency, detail) = match tokio::time::timeout(
                    timeout,
                    crate::server::admin::probe_connection_with_model(
                        &state,
                        connection,
                        Some(candidate.model.clone()),
                    ),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => (
                        false,
                        timeout.as_millis() as u64,
                        format!(
                            "probe timed out after {}ms; cancelled",
                            timeout.as_millis()
                        ),
                    ),
                };
                attempts.push(json!({
                    "connectionId": connection.id,
                    "connection": connection.name,
                    "ok": ok,
                    "latency_ms": latency,
                    "detail": detail,
                }));
                if ok {
                    winner = Some((connection.name.clone(), latency, detail));
                    break;
                }
                if !probe_failure_is_account_scoped(&state, &candidate.provider, &candidate.model, &detail) {
                    break;
                }
            }
            result["tested"] = json!(probed > 0);
            result["skipped"] = json!(probed == 0);
            result["ok"] = json!(winner.is_some());
            result["accountsAvailable"] = json!(accounts);
            match winner {
                Some((served_by, latency, detail)) => {
                    result["latency_ms"] = json!(latency);
                    result["detail"] = json!(detail);
                    result["servedBy"] = json!(served_by);
                }
                None => {
                    // Every account that was tried refused. Report the answer
                    // of the last one, which is the verdict that stopped the
                    // walk, and keep the per-account trail so an exhausted
                    // sibling reads differently from a misconfigured provider.
                    let last = attempts.last().cloned().unwrap_or(Value::Null);
                    result["latency_ms"] = last.get("latency_ms").cloned().unwrap_or(json!(0));
                    result["detail"] = last.get("detail").cloned().unwrap_or(json!("probe failed"));
                    result["accountsTried"] = json!(probed);
                }
            }
            result["attempts"] = json!(attempts);
        }
    }
    let tested = chain
        .iter()
        .filter(|c| c["tested"].as_bool().unwrap_or(false))
        .count();
    let passed = chain
        .iter()
        .filter(|c| c["ok"].as_bool().unwrap_or(false))
        .count();
    (
        axum::http::StatusCode::OK,
        axum::Json(json!({
            "model": model,
            "executed": execute,
            "unsaved": unsaved.is_some(),
            "runtime": {
                "max_retries": runtime.max_retries,
                "retry_delay_ms": runtime.retry_delay_ms,
                "failover_on_429": runtime.failover_on_429,
            },
            "skipReasons": skip_reasons,
            "candidates": chain,
            "probeBudget": if execute { json!({"maxProbes": MAX_COMBO_TEST_PROBES, "probesUsed": probes_used, "probeTimeoutMs": COMBO_TEST_PROBE_TIMEOUT.as_millis(), "budgetMs": COMBO_TEST_PROBE_BUDGET.as_millis()}) } else { Value::Null },
            "summary": if execute { json!({"total": tested, "passed": passed, "failed": tested - passed, "skipped": chain.iter().filter(|c| c["skipped"].as_bool().unwrap_or(false)).count()}) } else { Value::Null },
        })),
    )
        .into_response()
}

/// Does a failed probe answer belong to the credential rather than to the
/// request? Mirrors routing's own retry rule: the same candidate is answered on
/// a sibling account only for a subscription provider's 401/403/429, or for the
/// paid Go tier's 429. Everything else — a bad request, a broken model, a
/// transport failure — moves to the next candidate, so the probe must not walk
/// accounts that will repeat the answer.
fn probe_failure_is_account_scoped(
    state: &AppState,
    provider: &str,
    model: &str,
    detail: &str,
) -> bool {
    let Some(rest) = detail.strip_prefix("HTTP ") else {
        return false;
    };
    let code: u16 = rest
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if code != 429 {
        return matches!(code, 401 | 403) && crate::oauth::is_subscription_provider(provider);
    }
    crate::oauth::is_subscription_provider(provider)
        || (provider == "opencode-go" && !crate::router::combo::is_free_model(state, provider, model))
}

#[cfg(test)]
mod tests {
    use super::{
        preview_chain, probe_failure_is_account_scoped, probe_gate, ProbeGate,
        COMBO_TEST_PROBE_BUDGET, COMBO_TEST_PROBE_TIMEOUT, MAX_COMBO_TEST_PROBES,
    };
    use std::time::Duration;

    #[test]
    fn probe_gate_caps_total_probes_and_time() {
        // Under both bounds: one probe, capped at the per-probe timeout.
        match probe_gate(0, Duration::ZERO) {
            ProbeGate::Allowed(timeout) => assert_eq!(timeout, COMBO_TEST_PROBE_TIMEOUT),
            _ => panic!("first probe must be allowed"),
        }
        // Near the deadline the per-probe timeout shrinks to what remains.
        match probe_gate(1, COMBO_TEST_PROBE_BUDGET - Duration::from_secs(5)) {
            ProbeGate::Allowed(timeout) => assert_eq!(timeout, Duration::from_secs(5)),
            _ => panic!("probe inside the budget must be allowed"),
        }
        // The candidate x sibling fan-out stops at the total cap.
        assert!(matches!(
            probe_gate(MAX_COMBO_TEST_PROBES, Duration::ZERO),
            ProbeGate::CapReached
        ));
        assert!(matches!(
            probe_gate(MAX_COMBO_TEST_PROBES + 100, Duration::ZERO),
            ProbeGate::CapReached
        ));
        // And at the overall deadline, however few probes ran.
        assert!(matches!(
            probe_gate(0, COMBO_TEST_PROBE_BUDGET),
            ProbeGate::DeadlineExceeded
        ));
        assert!(matches!(
            probe_gate(0, COMBO_TEST_PROBE_BUDGET + Duration::from_secs(60)),
            ProbeGate::DeadlineExceeded
        ));
    }

    #[test]
    fn account_scoped_refusals_walk_to_a_sibling() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        // The paid Go tier's 429 answers the account, so the next one is worth
        // a probe.
        assert!(probe_failure_is_account_scoped(
            &state,
            "opencode-go",
            "deepseek-v4.1-flash",
            "HTTP 429: OpenCode Go usage limit reached (monthly, resets in 7d 5h)."
        ));
        // A subscription provider rotates its accounts on auth and quota alike.
        for detail in ["HTTP 401: expired token", "HTTP 403: forbidden", "HTTP 429: limit"] {
            assert!(
                probe_failure_is_account_scoped(&state, "codex", "gpt-5.6", detail),
                "a sibling may still answer: {detail}"
            );
        }
    }

    #[test]
    fn request_scoped_refusals_stop_the_walk() {
        let state = crate::state::AppState::for_tests(Vec::new(), None);
        for detail in [
            "HTTP 400: model not supported",
            "HTTP 404: no such route",
            "HTTP 422: bad parameters",
            "HTTP 500: upstream boom",
            "HTTP 503: unavailable",
            "connection ok",
            // What a real transport failure looks like: `UpstreamError`'s
            // Display, and the subscription probe's own message.
            "error sending request for url (https://opencode.ai/zen/go/v1/chat/completions)",
            "Subscription upstream network error",
        ] {
            assert!(
                !probe_failure_is_account_scoped(&state, "opencode-go", "deepseek-v4.1-flash", detail),
                "every account repeats this: {detail}"
            );
        }
        // A keyed provider's 429 answers the model, not another account.
        assert!(!probe_failure_is_account_scoped(&state, "openrouter", "some-model", "HTTP 429: too many"));
        // The free Go tier is a shared lane, not a per-account subscription.
        assert!(!probe_failure_is_account_scoped(&state, "opencode-go", "beam-free", "HTTP 429: limit"));
    }

    #[test]
    fn preview_chain_judges_every_candidate_against_one_roster_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let state =
            crate::state::AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        let account = |id: &str| crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: id.into(),
            name: id.into(),
            api_key: Some("test-key".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: None,
        };
        state.refresh_account_pool("openai", vec![account("conn-a"), account("conn-b")]);
        let pinned = |pin: &str| crate::router::combo::Candidate {
            provider: "openai".into(),
            model: "gpt-4o".into(),
            combo: None,
            position: 0,
            weight: 1.0,
            order_locked: false,
            label: None,
            hidden: false,
            quota_only: false,
            decision_reason: None,
            pinned_connection_id: Some(pin.into()),
            allowed_connection_ids: Vec::new(),
            expansion_truncated: false,
            promoted_over_blocked: false,
        };
        let candidates = vec![pinned("conn-b"), pinned("conn-c")];
        let available = |chain: &[serde_json::Value]| {
            chain
                .iter()
                .map(|row| row["available"].as_bool().unwrap())
                .collect::<Vec<_>>()
        };
        // Prime the snapshot on the conn-a/conn-b roster, then swap
        // the live pool: the display chain still answers from the
        // one snapshot roster instead of mixing two pools, while a
        // fresh snapshot (the next preview) sees conn-c.
        let snapshot = crate::router::combo::CandidateTruthSnapshot::new();
        assert_eq!(
            available(&preview_chain(&state, &candidates, &snapshot)),
            vec![true, false]
        );
        state.refresh_account_pool("openai", vec![account("conn-c")]);
        assert_eq!(
            available(&preview_chain(&state, &candidates, &snapshot)),
            vec![true, false]
        );
        let fresh = crate::router::combo::CandidateTruthSnapshot::new();
        assert_eq!(
            available(&preview_chain(&state, &candidates, &fresh)),
            vec![false, true]
        );
    }
}
