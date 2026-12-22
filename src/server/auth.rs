//! Authentication policies (parity with the original authz pipeline's route
//! classes: PUBLIC / CLIENT_API / MANAGEMENT).
//!
//! - PUBLIC (health etc.) — never here, routes are unprotected upstream.
//! - INFERENCE (`/v1/chat|completions|messages|responses|...`): an API key
//!   (static `OMNIROUTE_API_KEY` or a dashboard-issued API key) presented as
//!   `Authorization: Bearer <key>` or Anthropic-native `x-api-key: <key>`, or
//!   an operator session, is always required. A fresh install with no key
//!   refuses inference with a clear error; the loopback dashboard/login
//!   still works so the operator can create the first key.
//! - MANAGEMENT (provider admin, logs, stats, settings, key CRUD):
//!   accepted credentials = valid dashboard session token (`sess_*`) or an
//!   `admin`-role API key or the static `OMNIROUTE_API_KEY`.

use crate::state::AppState;
use axum::http::HeaderMap;
use std::sync::Arc;

/// The raw `Authorization: Bearer <key>` value.
pub fn bearer_of(headers: &HeaderMap) -> Option<String> {
    bearer(headers)
}

/// The inference API key a request presented, whichever accepted header
/// carried it. Auth matrix (inference routes only — management/dashboard
/// never accept `x-api-key`, so an admin key in that header gains nothing):
///
/// - `Authorization: Bearer <key>` (non-session) takes precedence;
///   `x-api-key` is consulted only when no such Bearer is present. A
///   client sending both is judged by the Bearer alone: valid Bearer +
///   stale `x-api-key` admits, invalid Bearer + valid `x-api-key`
///   rejects. One credential decides, never a merge of two.
/// - A `sess_*` Bearer is a dashboard session, not an API key, so an
///   `x-api-key` riding beside it still resolves (and scopes) as the key.
/// - Empty/whitespace `x-api-key` is no credential, like an empty Bearer.
pub fn inference_key_of(headers: &HeaderMap) -> Option<String> {
    if let Some(b) = bearer(headers) {
        if !b.starts_with("sess_") {
            return Some(b);
        }
    }
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let (scheme, rest) = v.split_once(char::is_whitespace)?;
            scheme.eq_ignore_ascii_case("bearer").then_some(rest)
        })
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
/// inference request. A bearer key wins over an operator session cookie
/// riding along on the same request: keyed traffic must attribute to the
/// key, not to "dashboard operator". `None` when access is open (nothing
/// configured) or when the credential does not resolve.
pub fn inference_requester(state: &Arc<AppState>, headers: &HeaderMap) -> Option<String> {
    if let Some(key) = inference_key_of(headers) {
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
    }
    if operator_session(state, headers) {
        return Some("dashboard operator".to_string());
    }
    None
}

/// Id of the dashboard API key that admitted an inference request, for
/// spend attribution and `noLog` in `log_request`. `None` for the master
/// key or an operator session. Resolved the same way
/// `inference_requester` resolves its display name, so the log row's
/// requester and its spend attribution can never disagree.
pub fn inference_api_key_id(state: &Arc<AppState>, headers: &HeaderMap) -> Option<String> {
    let key = inference_key_of(headers)?;
    state
        .api_keys
        .by_key(&key)
        .filter(|entry| entry.is_active_at(crate::server::security::now_ms()))
        .map(|entry| entry.id)
}

/// Inference authorization: admitted = operator session, managed enabled
/// key, or the static master key. No key configured = no inference.
pub fn inference_allowed(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    if operator_session(state, headers) {
        return true;
    }
    if let Some(b) = inference_key_of(headers) {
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
    false
}

/// Effective client IP for lockout/default-password purposes. Forwarded
/// headers are honoured only when the direct peer is loopback (a same-host
/// reverse proxy); a remote peer cannot spoof its way into loopback, and
/// proxied remote users are not all "127.0.0.1" sharing one lockout.
/// Is this peer a trusted reverse proxy? Loopback always (same-host
/// proxy); otherwise only `OMNIROUTE_TRUSTED_PROXIES` IPs/CIDRs.
pub fn is_trusted_proxy_peer(ip: std::net::IpAddr, trusted: &[String]) -> bool {
    if ip.is_loopback() {
        return true;
    }
    trusted.iter().any(|entry| {
        let entry = entry.trim();
        if let Some((net, bits)) = entry.split_once('/') {
            let (Ok(net), Ok(bits)) = (net.parse::<std::net::IpAddr>(), bits.parse::<u32>()) else {
                return false;
            };
            match (ip, net) {
                (std::net::IpAddr::V4(a), std::net::IpAddr::V4(b)) if bits <= 32 => {
                    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
                    (u32::from(a) & mask) == (u32::from(b) & mask)
                }
                (std::net::IpAddr::V6(a), std::net::IpAddr::V6(b)) if bits <= 128 => {
                    let mask = if bits == 0 { 0 } else { u128::MAX << (128 - bits) };
                    (u128::from(a) & mask) == (u128::from(b) & mask)
                }
                _ => false,
            }
        } else {
            entry.parse::<std::net::IpAddr>().is_ok_and(|e| e == ip)
        }
    })
}

pub fn client_ip(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
) -> std::net::IpAddr {
    client_ip_trusted(remote, headers, &[])
}

pub fn client_ip_trusted(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
    trusted_proxies: &[String],
) -> std::net::IpAddr {
    if is_trusted_proxy_peer(remote.ip(), trusted_proxies) {
        for name in ["x-forwarded-for", "x-real-ip"] {
            if let Some(raw) = headers.get(name).and_then(|v| v.to_str().ok()) {
                let entries: Vec<std::net::IpAddr> = raw
                    .split(',')
                    .filter_map(|part| part.trim().parse().ok())
                    .collect();
                if let Some(ip) = entries
                    .iter()
                    .rev()
                    .find(|ip| !ip.is_loopback() && !is_trusted_proxy_peer(**ip, trusted_proxies))
                    .or_else(|| entries.first())
                {
                    return *ip;
                }
            }
        }
        if let Some(forwarded) = headers.get("forwarded").and_then(|v| v.to_str().ok()) {
            for part in forwarded.split(';') {
                if let Some(value) = part.trim().strip_prefix("for=") {
                    let value = value.trim_matches('"').trim_matches(|c| c == '[' || c == ']');
                    let value = value.rsplit_once(':').map(|(h, _)| h).unwrap_or(value);
                    if let Ok(ip) = value.parse::<std::net::IpAddr>() {
                        return ip;
                    }
                }
            }
        }
    }
    remote.ip()
}

/// True only for a direct loopback peer with no proxy headers: behind a
/// same-host reverse proxy every remote user arrives from 127.0.0.1, and
/// the CHANGEME loopback-only rule must not treat them as local.
pub fn effectively_loopback(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
) -> bool {
    remote.ip().is_loopback()
        && client_ip(remote, headers).is_loopback()
        && headers.get("x-forwarded-for").is_none()
        && headers.get("forwarded").is_none()
        && headers.get("x-real-ip").is_none()
}

/// Model-access verdict for an inference request.
///
/// `None` = unrestricted (no key match, master key, or a key with no
/// model restriction and no provider list);
/// `Some(entry)` = the matched dashboard key, whose allow lists gate the
/// request. A non-empty `allowed_providers` scopes the key even in
/// `all` mode and even for admin role: an explicitly set provider list
/// is never inert.
pub fn model_access_entry(state: &Arc<AppState>, headers: &HeaderMap) -> Option<crate::server::security::ApiKeyEntry> {
    let key = inference_key_of(headers)?;
    let entry = state.api_keys.by_key(&key)?;
    if !entry.is_active_at(crate::server::security::now_ms()) {
        return None;
    }
    if entry.allowed_providers.is_empty()
        && (entry.role == "admin" || entry.model_access_mode == "all")
    {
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
    let key = inference_key_of(headers)?;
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
        // A non-session Bearer (API key) must not shadow the dashboard
        // cookie: cookie-only JS auth sends no Bearer at all, and a
        // stray key header must not log the operator out.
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
        && !state.api_keys.ever_configured()
        && !state.auth.login_enabled
    {
        return Ok(()); // nothing configured → local dev default
    }
    Err(crate::errors::ApiError::new(
        401,
        "management access denied: log in via /v1/auth/login or use an admin API key",
    ))
}

/// Who is calling, for the audit trail: credential class plus the
/// managed key's name/id when one admitted the request. Never the
/// secret itself.
pub fn actor_label(state: &Arc<AppState>, headers: &HeaderMap) -> String {
    if operator_session(state, headers) {
        return "operator-session".to_string();
    }
    if let Some(b) = bearer(headers) {
        if let Some(expected) = state.config.api_key.as_deref() {
            if crate::constant_time_eq(&b, expected) {
                return "master-key".to_string();
            }
        }
        if let Some(e) = state.api_keys.by_key(&b) {
            if e.is_active_at(crate::server::security::now_ms()) {
                let name = e.name.trim();
                return format!(
                    "{}-key:{}",
                    if e.role == "admin" { "admin" } else { "api" },
                    if name.is_empty() { e.id.as_str() } else { name }
                );
            }
        }
        return "invalid-credential".to_string();
    }
    "anonymous".to_string()
}

/// True when the only credential presented is an admin-role API key
/// (no operator session, not the master key). Admin keys are scoped
/// management automation, not the operator: they must not mint or
/// reveal credentials, promote keys, or stop the service — a leaked
/// admin key otherwise survives password rotation with full control.
pub fn is_admin_key_credential(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    if operator_session(state, headers) {
        return false;
    }
    let Some(b) = bearer(headers) else { return false };
    if let Some(expected) = state.config.api_key.as_deref() {
        if crate::constant_time_eq(&b, expected) {
            return false;
        }
    }
    state.api_keys.by_key(&b).is_some_and(|e| {
        e.is_active_at(crate::server::security::now_ms()) && e.role == "admin"
    })
}

/// Gate for surfaces an admin API key must not reach (credential
/// minting/reveal/promotion, service control). Operator session,
/// master key and the unconfigured local-dev default pass; callers
/// run `require_management` first for the general check.
pub fn require_not_admin_key(
    state: &Arc<AppState>,
    headers: &HeaderMap,
    surface: &str,
) -> Result<(), crate::errors::ApiError> {
    if is_admin_key_credential(state, headers) {
        return Err(crate::errors::ApiError::new(
            403,
            format!(
                "{surface} requires an operator session or the master key: admin API keys are scoped management automation, not the operator"
            ),
        ));
    }
    Ok(())
}

/// Inference check.
pub fn require(state: &Arc<AppState>, headers: &HeaderMap) -> Result<(), crate::errors::ApiError> {
    if inference_allowed(state, headers) {
        Ok(())
    } else if inference_key_of(headers).is_none()
        && state.config.api_key.is_none()
        && !state.api_keys.ever_configured()
    {
        Err(crate::errors::ApiError::new(
            401,
            "no API key configured: inference requires an API key — create one on the dashboard API keys page (loopback login still works) or set OMNIROUTE_API_KEY to a real random key (16+ chars) and restart",
        ))
    } else {
        Err(crate::errors::ApiError::new(
            401,
            "invalid or missing API key: send it as 'Authorization: Bearer <key>' or 'x-api-key: <key>'",
        ))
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
    if state.config.api_key.is_none()
        && keys_empty
        && !state.api_keys.ever_configured()
        && !state.auth.login_enabled
    {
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
    fn bearer_scheme_is_case_insensitive() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            "bearer sk-test".parse().unwrap(),
        );
        assert_eq!(bearer(&headers).as_deref(), Some("sk-test"));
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
    fn admin_key_is_scoped_not_operator() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let headers = headers_with_bearer(Some(&admin.key));
        assert!(management_allowed(&state, &headers).is_ok());
        assert!(is_admin_key_credential(&state, &headers));
        assert_eq!(actor_label(&state, &headers), "admin-key:automation");
        let err = require_not_admin_key(&state, &headers, "service control").unwrap_err();
        assert_eq!(err.status, 403);
        assert_eq!(state.api_keys.revoke_admin_keys().unwrap(), 1);
        assert!(management_allowed(&state, &headers).is_err());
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
        // treated as no credential: a fresh install with no API key
        // refuses inference (the operator session above still works,
        // so the dashboard can create the first key).
        assert!(!inference_allowed(
            &state,
            &headers_with_bearer(Some("sess_bogus"))
        ));
        assert!(!inference_allowed(&state, &headers_with_bearer(Some(""))));
        assert!(!inference_allowed(&state, &headers_with_bearer(None)));
        let err = require(&state, &headers_with_bearer(None)).unwrap_err();
        assert_eq!(err.status, 401);
        assert!(err.message.contains("no API key configured"), "{}", err.message);
    }
}

#[cfg(test)]
mod roxy3_tests {
    use super::*;
    #[test]
    fn bearer_scheme_is_case_insensitive() {
        for value in ["Bearer tok", "bearer tok", "BEARER  tok"] {
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::header::AUTHORIZATION,
                value.parse().unwrap(),
            );
            assert_eq!(bearer_of(&headers).as_deref(), Some("tok"), "{value}");
        }
        let mut headers = HeaderMap::new();
        headers.insert(axum::http::header::AUTHORIZATION, "Bearer".parse().unwrap());
        assert_eq!(bearer_of(&headers), None);
    }

    #[test]
    fn keyed_request_attributes_to_the_key_not_the_operator_session() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let created = state
            .api_keys
            .try_create("prod-main", "user", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let token = state.auth.login("CHANGEME").expect("default password logs in");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", created.key).parse().unwrap(),
        );
        headers.insert(
            axum::http::header::COOKIE,
            format!("omniroute_session={token}").parse().unwrap(),
        );
        assert_eq!(
            inference_requester(&state, &headers).as_deref(),
            Some("prod-main")
        );
        assert_eq!(
            inference_api_key_id(&state, &headers).as_deref(),
            Some(created.id.as_str())
        );
        // Session alone still attributes to the operator, with no key id.
        let mut session_only = HeaderMap::new();
        session_only.insert(
            axum::http::header::COOKIE,
            format!("omniroute_session={token}").parse().unwrap(),
        );
        assert_eq!(
            inference_requester(&state, &session_only).as_deref(),
            Some("dashboard operator")
        );
        assert_eq!(inference_api_key_id(&state, &session_only), None);
    }

    #[test]
    fn x_api_key_is_an_inference_alias_never_a_management_credential() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let user = state
            .api_keys
            .try_create("anthropic-client", "user", Some("restricted"), vec!["only-this".into()], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let with = |bearer: Option<&str>, x: Option<&str>| {
            let mut headers = HeaderMap::new();
            if let Some(b) = bearer {
                headers.insert(axum::http::header::AUTHORIZATION, format!("Bearer {b}").parse().unwrap());
            }
            if let Some(x) = x {
                headers.insert("x-api-key", x.parse().unwrap());
            }
            headers
        };
        // Anthropic-native presentation admits, attributes and scopes
        // exactly like Bearer.
        let h = with(None, Some(&user.key));
        assert!(inference_allowed(&state, &h));
        assert!(require(&state, &h).is_ok());
        assert_eq!(inference_requester(&state, &h).as_deref(), Some("anthropic-client"));
        assert_eq!(inference_api_key_id(&state, &h).as_deref(), Some(user.id.as_str()));
        assert_eq!(model_access_entry(&state, &h).map(|e| e.id), Some(user.id.clone()));
        // Wrong x-api-key rejects and the 401 names both accepted headers.
        let err = require(&state, &with(None, Some("sk-wrong"))).unwrap_err();
        assert_eq!(err.status, 401);
        assert!(err.message.contains("Authorization: Bearer"), "{}", err.message);
        assert!(err.message.contains("x-api-key"), "{}", err.message);
        // Precedence: a non-session Bearer decides alone, either way.
        assert!(inference_allowed(&state, &with(Some(&user.key), Some("sk-wrong"))));
        assert!(!inference_allowed(&state, &with(Some("sk-wrong"), Some(&user.key))));
        // A session Bearer does not shadow the key beside it.
        let token = state.auth.login("CHANGEME").unwrap();
        assert_eq!(
            inference_key_of(&with(Some(&token), Some(&user.key))).as_deref(),
            Some(user.key.as_str())
        );
        // Empty x-api-key is no credential.
        assert_eq!(inference_key_of(&with(None, Some("  "))), None);
        // Inference only: even an admin key in x-api-key gains no
        // management access, while the same key as Bearer does.
        assert!(management_allowed(&state, &with(None, Some(&admin.key))).is_err());
        assert!(management_allowed(&state, &with(Some(&admin.key), None)).is_ok());
        assert!(!is_admin_key_credential(&state, &with(None, Some(&admin.key))));
    }

    #[test]
    fn x_api_key_entry_carries_provider_and_model_scope() {
        // Integration seam (A x-api-key x G1 per-key provider access): a
        // provider-scoped key presented Anthropic-style must resolve to
        // the same scoped entry Bearer presentation yields, or the
        // provider/model gates downstream would see an unscoped request.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let scoped = state
            .api_keys
            .try_create_scoped(
                "scoped-client",
                "user",
                Some("restricted"),
                vec!["only-this".into()],
                vec![],
                vec!["alpha".into()],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        // Provider list alone scopes even an `all`-mode key.
        let provider_only = state
            .api_keys
            .try_create_scoped(
                "provider-only",
                "user",
                None,
                vec![],
                vec![],
                vec!["beta".into()],
                false,
                false,
                false,
                None,
                None,
                false,
                None,
            )
            .unwrap();
        let via_x = |key: &str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-api-key", key.parse().unwrap());
            headers
        };
        let entry = model_access_entry(&state, &via_x(&scoped.key))
            .expect("x-api-key presentation must resolve the scoped entry");
        assert_eq!(entry.id, scoped.id);
        assert_eq!(entry.allowed_providers, vec!["alpha".to_string()]);
        assert_eq!(entry.allowed_models, vec!["only-this".to_string()]);
        let entry = model_access_entry(&state, &via_x(&provider_only.key))
            .expect("provider list scopes an all-mode key via x-api-key too");
        assert_eq!(entry.allowed_providers, vec!["beta".to_string()]);
    }
}
