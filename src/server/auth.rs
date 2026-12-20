//! Authentication policies (parity with the original authz pipeline's route
//! classes: PUBLIC / CLIENT_API / MANAGEMENT).
//!
//! - PUBLIC (health etc.) — never here, routes are unprotected upstream.
//! - INFERENCE (`/v1/chat|completions|messages|responses|...`): a Bearer key
//!   is required when any key is configured (static `OMNIROUTE_API_KEY` or
//!   dashboard-issued API keys); open access when none configured (dev).
//! - MANAGEMENT (provider admin, logs, stats, settings, key CRUD):
//!   accepted credentials = valid dashboard session token (`sess_*`) or an
//!   `admin`-role API key or the static `OMNIROUTE_API_KEY`.

use crate::state::AppState;
use axum::http::HeaderMap;
use std::sync::Arc;

/// The raw `Authorization: Bearer <key>` value, exposed so request handlers can
/// hand the key into the dispatch funnel for per-key model scoping.
pub fn bearer_of(headers: &HeaderMap) -> Option<String> {
    bearer(headers)
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// A valid dashboard operator session. The dashboard's own
/// Playground/Translator/model picker call inference endpoints with
/// the session token; the operator who can reconfigure every
/// provider is not less trusted than an API key holder.
fn operator_session(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    session_token(headers)
        .map(|t| state.auth.session_valid(&t))
        .unwrap_or(false)
}

/// Name of the dashboard API key (or the static master key) that admitted an
/// inference request. `None` when access is open (nothing configured) or when
/// the credential does not resolve to a managed key.
pub fn inference_requester(state: &Arc<AppState>, headers: &HeaderMap) -> Option<String> {
    if operator_session(state, headers) {
        return Some("dashboard operator".to_string());
    }
    let key = bearer(headers)?;
    if let Some(entry) = state.api_keys.by_key(&key) {
        if entry.is_active_at(crate::server::security::now_ms()) {
            let name = entry.name.trim();
            return Some(if name.is_empty() { entry.id } else { name.to_string() });
        }
    }
    if let Some(expected) = state.config.api_key.as_deref() {
        if crate::constant_time_eq(&key, expected) {
            return Some("master key".to_string());
        }
    }
    None
}

/// Inference authorization: admitted keys = managed enabled key, or the
/// static master key; open access when none is configured (dev default).
pub fn inference_allowed(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    if operator_session(state, headers) {
        return true;
    }
    if let Some(b) = bearer(headers) {
        if state.api_keys.matches_enabled(&b) {
            state.api_keys.touch(&b);
            return true;
        }
        if let Some(expected) = state.config.api_key.as_deref() {
            if crate::constant_time_eq(&b, expected) {
                return true;
            }
        }
        return false;
    }
    // Open access only when no key could authenticate anyway. An expired
    // key still counts as configured: expiry must close access, never
    // silently reopen the gateway to everyone.
    state.config.api_key.is_none() && state.api_keys.list().iter().all(|k| !k.enabled)
}

/// Model-access verdict for an inference request.
///
/// `None` = unrestricted (no key match, master key, admin role or `all` mode);
/// `Some(entry)` = the matched dashboard key, whose allow lists gate the model.
pub fn model_access_entry(state: &Arc<AppState>, headers: &HeaderMap) -> Option<crate::server::security::ApiKeyEntry> {
    let key = bearer(headers)?;
    let entry = state.api_keys.by_key(&key)?;
    if !entry.is_active_at(crate::server::security::now_ms()) {
        return None;
    }
    if entry.model_access_mode != "restricted" || entry.role == "admin" {
        return None;
    }
    Some(entry)
}

/// Spend-limit verdict for the admitting dashboard key, if it has
/// reached a daily/weekly cap. Every inference funnel (chat,
/// passthrough, search, raw) must check this before dispatch, or a
/// capped key spends freely outside `handle_chat`.
pub fn spend_limit_error(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Option<crate::errors::ApiError> {
    let key = bearer(headers)?;
    let entry = state.api_keys.by_key(&key)?;
    if !entry.is_active_at(crate::server::security::now_ms()) {
        return None;
    }
    let window = entry.spend_limit_exceeded(crate::server::security::now_ms())?;
    Some(crate::errors::ApiError::new(
        429,
        format!(
            "API key '{}' has reached its {window} spend limit; ask an administrator to raise it on the API keys page",
            entry.name
        ),
    ))
}

/// Session token: `Authorization: Bearer sess_...` or cookie
/// `omniroute_session=...`.
pub fn session_token(headers: &HeaderMap) -> Option<String> {
    if let Some(b) = bearer(headers) {
        if b.starts_with("sess_") {
            return Some(b);
        }
        return None;
    }
    headers
        .get(axum::http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| {
            c.split(';').find_map(|part| {
                let p = part.trim();
                p.strip_prefix("omniroute_session=").map(str::to_string)
            })
        })
}

/// Management authorization: session token, admin API key, or master key.
pub fn management_allowed(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), crate::errors::ApiError> {
    if let Some(t) = session_token(headers) {
        if state.auth.session_valid(&t) {
            return Ok(());
        }
    }
    if let Some(b) = bearer(headers) {
        if let Some(expected) = state.config.api_key.as_deref() {
            if crate::constant_time_eq(&b, expected) {
                return Ok(());
            }
        }
        if let Some(e) = state.api_keys.by_key(&b) {
            if e.is_active_at(crate::server::security::now_ms()) && e.role == "admin" {
                state.api_keys.touch(&b);
                return Ok(());
            }
        }
    }
    let keys_empty = state.api_keys.list().iter().all(|k| !k.enabled);
    if state.config.api_key.is_none()
        && keys_empty
        && !state.auth.login_enabled
    {
        return Ok(()); // nothing configured → local dev default
    }
    Err(crate::errors::ApiError::new(
        401,
        "management access denied: log in via /v1/auth/login or use an admin API key",
    ))
}

/// Inference check.
pub fn require(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(), crate::errors::ApiError> {
    if inference_allowed(state, headers) {
        Ok(())
    } else {
        Err(crate::errors::ApiError::new(401, "invalid or missing API key"))
    }
}

/// Operator gate for surfaces that read or replace live state (backup,
/// vault passphrase): a **valid session token** only, plus the local-dev
/// default when the server is unconfigured. Deliberately excludes admin
/// API keys and the master key — a scope-limited key holder must not
/// reach these surfaces.
pub fn require_operator(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    surface: &str,
) -> Result<(), crate::errors::ApiError> {
    if session_token(headers)
        .map(|t| state.auth.session_valid(&t))
        .unwrap_or(false)
    {
        return Ok(());
    }
    let keys_empty = state.api_keys.list().iter().all(|k| !k.enabled);
    if state.config.api_key.is_none() && keys_empty && !state.auth.login_enabled {
        return Ok(()); // local-dev default, same policy as management
    }
    // An invalid/expired session token is 401 (log in again); a
    // non-session credential is 403 (right kind of login, wrong
    // credential class for this surface).
    if session_token(headers).is_some() {
        return Err(crate::errors::ApiError::new(
            401,
            format!("session expired for {surface}: log in via /v1/auth/login"),
        ));
    }
    Err(crate::errors::ApiError::new(
        if bearer(headers).is_some() { 403 } else { 401 },
        if bearer(headers).is_some() {
            format!("an API key is not accepted for {surface}: log in via /v1/auth/login")
        } else {
            format!("operator access required for {surface}: log in via /v1/auth/login")
        },
    ))
}

/// Management check (Err shape identical to `require`).
pub fn require_management(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), crate::errors::ApiError> {
    management_allowed(state, headers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers_with_bearer(value: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(v) = value {
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {v}").parse().unwrap(),
            );
        }
        headers
    }

    #[test]
    fn operator_gate_distinguishes_expired_session_from_api_key() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        // Expired/invalid session: 401 so the dashboard prompts re-login.
        let err = require_operator(&state, &headers_with_bearer(Some("sess_expired")), "vault passphrase")
            .unwrap_err();
        assert_eq!(err.status, 401);
        assert!(err.message.contains("session expired"), "{}", err.message);
        // Non-session credential: 403, API keys never reach this surface.
        let err = require_operator(&state, &headers_with_bearer(Some("sk-admin")), "vault passphrase")
            .unwrap_err();
        assert_eq!(err.status, 403);
        // No credential at all: 401.
        let err = require_operator(&state, &headers_with_bearer(None), "vault passphrase")
            .unwrap_err();
        assert_eq!(err.status, 401);
    }

    #[test]
    fn operator_session_is_admitted_to_inference() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let token = state
            .auth
            .login("CHANGEME")
            .expect("default password logs in");
        let headers = headers_with_bearer(Some(&token));
        assert!(inference_allowed(&state, &headers));
        assert_eq!(
            inference_requester(&state, &headers).as_deref(),
            Some("dashboard operator")
        );
        // A bogus session is not admitted, and an empty Bearer is
        // treated as no credential (open-dev default applies).
        assert!(!inference_allowed(
            &state,
            &headers_with_bearer(Some("sess_bogus"))
        ));
        assert!(inference_allowed(&state, &headers_with_bearer(Some(""))));
    }
}
