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
            let (scheme, rest) = v.split_once(' ')?;
            if !scheme.eq_ignore_ascii_case("bearer") {
                return None;
            }
            let token = rest.trim_start_matches(' ');
            if token.is_empty() || token.chars().any(char::is_whitespace) {
                return None;
            }
            Some(token.to_string())
        })
}

/// Duplicated credential headers are ambiguous: `HeaderMap::get`
/// silently picks the first, so a second `Authorization` (or
/// `x-api-key`, or a second session cookie) could be the one a
/// proxy/logging layer judged. Reject rather than guess which
/// credential the caller meant.
pub fn ambiguous_credentials(headers: &HeaderMap) -> bool {
    if headers.get_all(axum::http::header::AUTHORIZATION).iter().count() > 1
        || headers.get_all("x-api-key").iter().count() > 1
    {
        return true;
    }
    let sessions = headers
        .get_all(axum::http::header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|c| c.split(';'))
        .filter(|part| part.trim().starts_with("omniroute_session="))
        .count();
    sessions > 1
}

/// An explicit non-session Bearer credential was presented. Such a
/// credential decides alone everywhere (see `inference_allowed`);
/// operator-only surfaces use this to refuse API-key-plus-cookie
/// requests instead of honouring the cookie.
pub fn explicit_api_key_bearer(headers: &HeaderMap) -> bool {
    bearer(headers).is_some_and(|b| !b.starts_with("sess_"))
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
        // An explicit key that does not resolve decides alone: the
        // ambient cookie must not re-attribute (or admit) it.
        return None;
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
    if ambiguous_credentials(headers) {
        return false;
    }
    // One credential decides: an explicit key (Bearer non-session or
    // `x-api-key`) is judged alone, so an invalid/restricted key
    // cannot ride a valid operator cookie into unrestricted access.
    // The session (Bearer `sess_*` or cookie) admits only when no
    // explicit key was presented.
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
    operator_session(state, headers)
}

/// Is this peer a trusted reverse proxy? Loopback always (same-host
/// proxy); otherwise only `OMNIROUTE_TRUSTED_PROXIES` IPs/CIDRs.
/// Forwarded headers are *believed* (client identity, scheme) only
/// from such a peer: a remote peer cannot spoof its way into
/// loopback or pick a fresh lockout identity per attempt, and
/// proxied remote users are not all "127.0.0.1" sharing one lockout.
/// IPv4-mapped spellings are normalized first, so a dual-stack `::`
/// bind's `::ffff:127.0.0.1` peer is the loopback peer it is.
pub fn is_trusted_proxy_peer(ip: std::net::IpAddr, trusted: &[String]) -> bool {
    let ip = crate::normalize_ip(ip);
    if ip.is_loopback() {
        return true;
    }
    trusted.iter().any(|entry| {
        let entry = entry.trim();
        if let Some((net, bits)) = entry.split_once('/') {
            let (Ok(net), Ok(bits)) = (net.parse::<std::net::IpAddr>(), bits.parse::<u32>()) else {
                return false;
            };
            match (ip, crate::normalize_ip(net)) {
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
            entry
                .parse::<std::net::IpAddr>()
                .is_ok_and(|e| crate::normalize_ip(e) == ip)
        }
    })
}

/// Headers that indicate a proxy forwarded this request. Presence
/// is never believed as identity and never grants trust; its only
/// effect is removing the CHANGEME bootstrap privilege (and, when
/// no header names a client, bucketing lockout separately from the
/// operator). A proxy that strips `X-Forwarded-For` but sets e.g.
/// `CF-Connecting-IP` or `Via` must not present remote users as
/// direct loopback peers. See `has_proxy_indication`: allowlist-grade, never an
/// enumerated denylist of spellings.
pub const PROXY_CLIENT_HEADERS: [&str; 26] = [
    "x-forwarded-for",
    "x-real-ip",
    "real-ip",
    "x-remote-ip",
    "remote-ip",
    "x-remote-addr",
    "remote-addr",
    "x-originating-ip",
    "cf-connecting-ip",
    "cf-connecting-ipv6",
    "true-client-ip",
    "x-cluster-client-ip",
    "x-original-forwarded-for",
    "x-client-ip",
    "client-ip",
    "x-clientip",
    "clientip",
    "fastly-client-ip",
    "x-azure-clientip",
    "x-proxyuser-ip",
    "x-proxy-ip",
    "proxy-ip",
    "x-envoy-external-address",
    "x-forwarded",
    "forwarded-for",
    "x-forwarded-ip",
];

/// Allowlist-grade proxy indication: bootstrap privilege (CHANGEME
/// login, lockout exemption, stop token) is granted only when every
/// header is one a direct client is known to send. The old
/// denylist of spellings kept missing the next proxy's header
/// (`x-remote-ip`, `cf-ray`, `fly-request-id`, `traceparent`, …),
/// presenting remote users behind a same-host proxy as direct
/// loopback. Inverted: an unrecognised header — any unknown `x-*`,
/// CDN/trace/cache family, or nonstandard name — removes the
/// privilege. A false positive only refuses the bootstrap lane to
/// a client sending exotic headers; it never grants anything.
pub fn has_proxy_indication(headers: &HeaderMap) -> bool {
    headers.keys().any(|name| !is_direct_client_header(name.as_str()))
}

fn is_direct_client_header(name: &str) -> bool {
    // Known client/SDK header families.
    if name.starts_with("sec-")
        || name.starts_with("x-omniroute-")
        || name.starts_with("x-stainless-")
        || name.starts_with("x-claude-")
        || name.starts_with("anthropic-")
        || name.starts_with("openai-")
        || name.starts_with("x-openai-")
        || name.starts_with("x-anthropic-")
        || name.starts_with("accept")
        || name.starts_with("content-")
        || name.starts_with("if-")
    {
        return true;
    }
    matches!(
        name,
        "host" | "connection" | "authorization" | "cookie" | "origin"
            | "referer" | "user-agent" | "cache-control" | "pragma"
            | "dnt" | "upgrade-insecure-requests" | "te" | "trailer"
            | "transfer-encoding" | "expect" | "range" | "date"
            | "x-api-key" | "x-request-id" | "x-correlation-id"
            | "x-app" | "x-purpose" | "x-moz" | "purpose"
            | "priority" | "viewport-width" | "width" | "device-memory"
            | "downlink" | "ect" | "rtt" | "save-data" | "keep-alive"
            | "upgrade" | "from" | "idempotency-key"
    )
}

pub fn forwarded_proto(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
    trusted_proxies: &[String],
) -> Option<String> {
    if !is_trusted_proxy_peer(remote.ip(), trusted_proxies) {
        return None;
    }
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| v == "http" || v == "https")
}

pub fn forwarded_host(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
    trusted_proxies: &[String],
) -> Option<String> {
    if !is_trusted_proxy_peer(remote.ip(), trusted_proxies) {
        return None;
    }
    let raw = headers.get("x-forwarded-host").and_then(|v| v.to_str().ok())?;
    let host = raw.split(',').next()?.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 255
        || host.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '/' | '@' | '?' | '#' | '_')
        })
    {
        return None;
    }
    Some(host)
}

/// Parse one forwarded client header strictly: every chain entry
/// must be an IP. Dropping unparseable entries (the old behaviour)
/// let a chain like `198.51.100.9, garbage` fall back to an entry
/// the sender chose, and pure garbage collapse onto the peer.
fn parse_forwarded_chain(raw: &str) -> Option<Vec<std::net::IpAddr>> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        out.push(crate::normalize_ip(part.parse().ok()?));
    }
    (!out.is_empty()).then_some(out)
}

/// `Forwarded: for=...` values: quoted, bracketed IPv6, optional
/// port, or obfuscated (`for=_hidden`, `for=unknown`) — the last
/// two name no client and are unparseable for identity purposes.
fn parse_forwarded_header(raw: &str) -> Option<Vec<std::net::IpAddr>> {
    let mut out = Vec::new();
    for element in raw.split(',') {
        for part in element.split(';') {
            let part = part.trim();
            let Some(value) = part
                .strip_prefix("for=")
                .or_else(|| part.strip_prefix("For="))
            else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            let value = if let Some(rest) = value.strip_prefix('[') {
                rest.split(']').next().unwrap_or(rest)
            } else {
                // Strip a `:port` suffix from an IPv4 value; a bare
                // IPv6 value has several colons and stays whole.
                match value.rsplit_once(':') {
                    Some((host, port))
                        if host.parse::<std::net::Ipv4Addr>().is_ok()
                            && !port.is_empty()
                            && port.bytes().all(|b| b.is_ascii_digit()) =>
                    {
                        host
                    }
                    _ => value,
                }
            };
            out.push(crate::normalize_ip(value.parse().ok()?));
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Lockout identity for a login attempt, by trust layer:
///
/// - Untrusted peer: the peer itself; forwarded headers are
///   ignored entirely, so rotating them changes nothing.
/// - Trusted proxy peer with a client header: the rightmost chain
///   entry that is neither loopback nor itself a trusted proxy
///   (the entry the nearest trusted proxy appended), else the
///   first entry. Strict parsing: any unparseable entry buckets
///   as `UnparseableProxy`, never as the peer.
/// - Trusted proxy peer with proxy indication but no client
///   header: `ProxiedUnknown`.
/// - Trusted peer, no proxy indication: the peer (the operator's
///   own direct loopback lane).
pub fn login_identity(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
    trusted_proxies: &[String],
) -> crate::server::security::LoginIdentity {
    use crate::server::security::LoginIdentity;
    let peer = crate::normalize_ip(remote.ip());
    if !is_trusted_proxy_peer(peer, trusted_proxies) {
        return LoginIdentity::Ip(peer);
    }
    // First present client header decides; a present-but-broken
    // header must not fall through to a later header or the peer.
    for name in PROXY_CLIENT_HEADERS {
        if let Some(raw) = headers.get(name) {
            let Some(entries) = raw.to_str().ok().and_then(parse_forwarded_chain) else {
                return LoginIdentity::UnparseableProxy;
            };
            let chosen = entries
                .iter()
                .rev()
                .find(|ip| {
                    !crate::is_loopback_ip(**ip)
                        && !is_trusted_proxy_peer(**ip, trusted_proxies)
                })
                .or_else(|| entries.first())
                .copied()
                .unwrap_or(peer);
            return LoginIdentity::Ip(chosen);
        }
    }
    if let Some(raw) = headers.get("forwarded") {
        let Some(entries) = raw.to_str().ok().and_then(parse_forwarded_header) else {
            return LoginIdentity::UnparseableProxy;
        };
        let chosen = entries
            .iter()
            .rev()
            .find(|ip| {
                !crate::is_loopback_ip(**ip) && !is_trusted_proxy_peer(**ip, trusted_proxies)
            })
            .or_else(|| entries.first())
            .copied()
            .unwrap_or(peer);
        return LoginIdentity::Ip(chosen);
    }
    if has_proxy_indication(headers) {
        return LoginIdentity::ProxiedUnknown;
    }
    LoginIdentity::Ip(peer)
}

/// Effective client IP where a plain address is needed. Derived
/// from `login_identity` so the two can never disagree; the
/// unparseable/unknown proxy buckets report the peer address here
/// (callers that count lockout use the identity, not this).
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
    match login_identity(remote, headers, trusted_proxies) {
        crate::server::security::LoginIdentity::Ip(ip) => ip,
        _ => crate::normalize_ip(remote.ip()),
    }
}

/// True only for a direct loopback peer with no proxy indication:
/// behind a same-host reverse proxy every remote user arrives from
/// 127.0.0.1, and the CHANGEME loopback-only rule (and the
/// stop-token lane) must not treat them as local. Presence of a
/// proxy header only ever *removes* this privilege; it is never
/// believed as identity, so a local client adding one can only
/// refuse itself the bootstrap password, not gain anything.
pub fn effectively_loopback(
    remote: std::net::SocketAddr,
    headers: &HeaderMap,
) -> bool {
    crate::is_loopback_ip(remote.ip()) && !has_proxy_indication(headers)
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
    Some(crate::errors::ApiError::insufficient_quota(format!(
        "API key '{}' has reached its {window} spend limit; ask an administrator to raise it on the API keys page",
        entry.name
    )))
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

/// Unconfigured local-dev default: no master key, no ACTIVE
/// dashboard key (expired/disabled/placeholder keys do not count
/// as enabled anywhere), keys never configured, login disabled.
/// The `ever_configured` leg is load-bearing: an expired-only key
/// store must stay closed, never resurrect the open default.
pub fn open_dev_default(state: &AppState) -> bool {
    let now = crate::server::security::now_ms();
    state.config.api_key.is_none()
        && state.api_keys.list().iter().all(|k| !k.is_active_at(now))
        && !state.api_keys.ever_configured()
        && !state.auth.login_enabled
}

/// Truthful `api_auth` label: key-required whenever inference
/// would refuse a keyless caller (master key set, any active key,
/// or keys ever configured — expired/disabled-only stores stay
/// closed), open only on a genuinely unconfigured install.
pub fn api_auth_label(state: &AppState) -> &'static str {
    let now = crate::server::security::now_ms();
    if state.config.api_key.is_some()
        || state.api_keys.ever_configured()
        || state.api_keys.list().iter().any(|k| k.is_active_at(now))
    {
        "key-required"
    } else {
        "open"
    }
}

/// Management authorization: session token, admin API key, or master key.
pub fn management_allowed(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Result<(), crate::errors::ApiError> {
    if ambiguous_credentials(headers) {
        return Err(crate::errors::ApiError::new(
            401,
            "ambiguous credentials: send exactly one Authorization header and one session cookie",
        ));
    }
    // One credential decides (see `inference_allowed`): a non-session
    // Bearer is judged alone — an invalid or non-admin key must not
    // fall back to a valid operator cookie riding along.
    if let Some(b) = bearer(headers).filter(|b| !b.starts_with("sess_")) {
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
        return Err(crate::errors::ApiError::new(
            401,
            "management access denied: the presented API key is not an admin key (a session cookie does not override an explicit credential)",
        ));
    }
    if let Some(t) = session_token(headers) {
        if state.auth.session_valid(&t) {
            return Ok(());
        }
    }
    if open_dev_default(state) {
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
    // Attribution follows the credential that decides: an explicit
    // non-session Bearer outranks an ambient operator cookie.
    if let Some(b) = bearer(headers).filter(|b| !b.starts_with("sess_")) {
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
    if operator_session(state, headers) {
        return "operator-session".to_string();
    }
    "anonymous".to_string()
}

/// True when the only credential presented is an admin-role API key
/// (no operator session, not the master key). Admin keys are scoped
/// management automation, not the operator: they must not mint or
/// reveal credentials, promote keys, or stop the service — a leaked
/// admin key otherwise survives password rotation with full control.
pub fn is_admin_key_credential(state: &Arc<AppState>, headers: &HeaderMap) -> bool {
    // An admin Bearer decides alone; a valid operator cookie beside
    // it does not promote the request to operator (see
    // `management_allowed`).
    let Some(b) = bearer(headers).filter(|b| !b.starts_with("sess_")) else {
        return false;
    };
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
    if ambiguous_credentials(headers) {
        return Err(crate::errors::ApiError::new(
            401,
            "ambiguous credentials: send exactly one Authorization header, one x-api-key header and one session cookie",
        ));
    }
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
    if ambiguous_credentials(headers) {
        return Err(crate::errors::ApiError::new(
            401,
            "ambiguous credentials: send exactly one Authorization header and one session cookie",
        ));
    }
    // An explicit API-key Bearer decides alone: it must not reach an
    // operator surface by riding a valid session cookie.
    if bearer(headers).is_some_and(|b| !b.starts_with("sess_")) {
        // Cookie + API key together: name the conflict instead of
        // telling a logged-in operator to log in. One credential
        // decides, and for operator surfaces it must be the session.
        let cookie_valid = session_token(headers)
            .map(|t| state.auth.session_valid(&t))
            .unwrap_or(false);
        let message = if cookie_valid {
            format!(
                "conflicting credentials for {surface}: a valid session cookie and an API key were both sent; remove the Authorization API key and send only the session cookie"
            )
        } else {
            format!("an API key is not accepted for {surface}: log in via /v1/auth/login")
        };
        return Err(crate::errors::ApiError::new(403, message));
    }
    if session_token(headers)
        .map(|t| state.auth.session_valid(&t))
        .unwrap_or(false)
    {
        return Ok(());
    }
    if open_dev_default(state) {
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

/// The credential proof that authorized one gated writer, captured
/// BEFORE the handler's authorization check (Eli BLOCK8). A writer
/// that authorizes once and then waits on the restore writer gate
/// inside its store must recheck the proof after the gate acquire:
/// a restore or password rotation landing during the wait evicts
/// the session / revokes the admin key / closes the open-dev
/// default, and the queued write must not land on the restored
/// state under the stale proof. Each kind rechecks what can
/// actually go stale for it: session = token + record generation
/// (+ on-disk record), admin = same key id still active admin
/// under the presented secret, master = presented secret still
/// the configured master key, open-dev = the unconfigured default
/// still holds. Secrets ride in memory only, exactly as in the
/// request headers; never log or persist a proof.
pub enum CredentialProof {
    Session { token: String, generation: u64 },
    Master { key: String },
    Admin { id: String, key: String },
    OpenDev,
}

impl CredentialProof {
    pub fn is_admin(&self) -> bool {
        matches!(self, CredentialProof::Admin { .. })
    }

    /// Is the proof still current right now? Callers that write
    /// must use [`Self::acquire_writer_gate`] instead, so the
    /// recheck and the write are atomic against every gated
    /// revoker (restore, rotation composite, logout, key CRUD);
    /// this bare form is for read-only previews after a long
    /// upload, where no gate is held.
    pub fn still_current(&self, state: &Arc<AppState>) -> bool {
        match self {
            CredentialProof::Session { token, generation } => {
                state.auth.proof_current(token, *generation)
            }
            CredentialProof::Master { key } => state
                .config
                .api_key
                .as_deref()
                .is_some_and(|expected| crate::constant_time_eq(key, expected)),
            CredentialProof::Admin { id, key } => {
                state.api_keys.by_key(key).is_some_and(|e| {
                    e.id == *id
                        && e.role == "admin"
                        && e.is_active_at(crate::server::security::now_ms())
                })
            }
            CredentialProof::OpenDev => open_dev_default(state),
        }
    }

    /// Take the restore writer gate, then recheck the proof
    /// inside it. `Some(guard)` = proof current; hold the guard
    /// across the whole writer so no gated revoker can interleave
    /// between the recheck and the write (store writers reenter
    /// the gate on the same thread). `None` = stale proof; the
    /// writer must not run and the caller answers 401.
    pub(crate) fn acquire_writer_gate(
        &self,
        state: &Arc<AppState>,
    ) -> Option<crate::server::backup::RestoreWriterGuard> {
        let guard = crate::server::backup::restore_writer_gate();
        if self.still_current(state) {
            Some(guard)
        } else {
            None
        }
    }
}

/// Capture the management proof a request presents, mirroring
/// `management_allowed` precedence exactly (one credential
/// decides): non-session Bearer first (master, then active admin
/// key), then a valid session, then the open-dev default. `None`
/// means no management proof was presented; the handler's
/// `require_management` produces the refusal. Capture BEFORE that
/// check: its admin `touch` and the session adoption check can
/// themselves wait on the writer gate.
pub fn capture_management_proof(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Option<CredentialProof> {
    let generation = state.auth.record_generation();
    if ambiguous_credentials(headers) {
        return None;
    }
    if let Some(b) = bearer(headers).filter(|b| !b.starts_with("sess_")) {
        if let Some(expected) = state.config.api_key.as_deref() {
            if crate::constant_time_eq(&b, expected) {
                return Some(CredentialProof::Master { key: b });
            }
        }
        if let Some(e) = state.api_keys.by_key(&b) {
            if e.is_active_at(crate::server::security::now_ms()) && e.role == "admin" {
                return Some(CredentialProof::Admin { id: e.id, key: b });
            }
        }
        return None;
    }
    if let Some(t) = session_token(headers) {
        if state.auth.session_valid(&t) {
            return Some(CredentialProof::Session {
                token: t,
                generation,
            });
        }
    }
    if open_dev_default(state) {
        return Some(CredentialProof::OpenDev);
    }
    None
}

/// Capture the operator proof a request presents, mirroring
/// `require_operator` exactly: an explicit API-key Bearer is
/// never an operator proof (not even beside a valid cookie or
/// under the open-dev default); a valid session is, and the
/// open-dev default is when no session was presented. Capture
/// BEFORE the operator check / any long upload.
pub fn capture_operator_proof(
    state: &Arc<AppState>,
    headers: &HeaderMap,
) -> Option<CredentialProof> {
    let generation = state.auth.record_generation();
    if ambiguous_credentials(headers) || explicit_api_key_bearer(headers) {
        return None;
    }
    if let Some(t) = session_token(headers) {
        if state.auth.session_valid(&t) {
            return Some(CredentialProof::Session {
                token: t,
                generation,
            });
        }
    }
    if open_dev_default(state) {
        return Some(CredentialProof::OpenDev);
    }
    None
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

#[cfg(test)]
mod g4_identity_tests {
    use super::*;
    use crate::server::security::LoginIdentity;

    fn remote(addr: &str) -> std::net::SocketAddr {
        addr.parse().unwrap()
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        headers
    }

    fn ip(s: &str) -> LoginIdentity {
        LoginIdentity::Ip(s.parse().unwrap())
    }

    #[test]
    fn untrusted_peer_forwarded_headers_are_ignored() {
        // Direct remote peer rotating XFF keeps one identity: its own.
        for xff in ["198.51.100.1", "198.51.100.2", "garbage"] {
            assert_eq!(
                login_identity(remote("203.0.113.7:1234"), &headers(&[("x-forwarded-for", xff)]), &[]),
                ip("203.0.113.7"),
                "{xff}"
            );
        }
        assert!(!effectively_loopback(
            remote("203.0.113.7:1234"),
            &headers(&[])
        ));
    }

    #[test]
    fn trusted_proxy_chain_rightmost_untrusted_wins_strictly() {
        let peer = remote("127.0.0.1:1234");
        // Chain identity is the rightmost non-loopback, non-trusted
        // entry; rotating the left entries changes nothing.
        assert_eq!(
            login_identity(peer, &headers(&[("x-forwarded-for", "198.51.100.10, 203.0.113.9")]), &[]),
            ip("203.0.113.9")
        );
        assert_eq!(
            login_identity(peer, &headers(&[("x-forwarded-for", "198.51.100.11, 203.0.113.9")]), &[]),
            ip("203.0.113.9")
        );
        // A trusted proxy hop at the right is skipped.
        let trusted = vec!["10.0.0.0/8".to_string()];
        assert_eq!(
            login_identity(peer, &headers(&[("x-forwarded-for", "203.0.113.9, 10.0.0.5")]), &trusted),
            ip("203.0.113.9")
        );
        // Any unparseable entry buckets separately, never as peer
        // and never as a sender-chosen surviving entry.
        for xff in ["garbage-0", "", " ", "203.0.113.9, garbage", "garbage, 203.0.113.9", "203.0.113.9,,198.51.100.1"] {
            assert_eq!(
                login_identity(peer, &headers(&[("x-forwarded-for", xff)]), &[]),
                LoginIdentity::UnparseableProxy,
                "{xff:?}"
            );
        }
        // Other client headers name the identity in trusted mode;
        // broken ones bucket unparseable instead of falling through.
        assert_eq!(
            login_identity(peer, &headers(&[("cf-connecting-ip", "203.0.113.20")]), &[]),
            ip("203.0.113.20")
        );
        assert_eq!(
            login_identity(peer, &headers(&[("true-client-ip", "203.0.113.21")]), &[]),
            ip("203.0.113.21")
        );
        assert_eq!(
            login_identity(peer, &headers(&[("x-real-ip", "junk"), ("cf-connecting-ip", "203.0.113.20")]), &[]),
            LoginIdentity::UnparseableProxy
        );
        assert_eq!(
            login_identity(peer, &headers(&[("forwarded", "for=203.0.113.22;proto=https")]), &[]),
            ip("203.0.113.22")
        );
        assert_eq!(
            login_identity(peer, &headers(&[("forwarded", "for=_hidden")]), &[]),
            LoginIdentity::UnparseableProxy
        );
        // Proxy indication without a client header: its own bucket.
        for name in ["via", "x-forwarded-host", "x-forwarded-proto", "x-forwarded-port"] {
            assert_eq!(
                login_identity(peer, &headers(&[(name, "whatever")]), &[]),
                LoginIdentity::ProxiedUnknown,
                "{name}"
            );
        }
        // No headers: the operator's own loopback lane.
        assert_eq!(login_identity(peer, &headers(&[]), &[]), ip("127.0.0.1"));
    }

    #[test]
    fn effectively_loopback_covers_every_proxy_indication() {
        for peer in ["127.0.0.1:1", "127.0.0.2:1", "[::1]:1", "[::ffff:127.0.0.1]:1"] {
            assert!(effectively_loopback(remote(peer), &headers(&[])), "{peer}");
            for name in [
                "x-forwarded-for", "x-real-ip", "forwarded", "via",
                "cf-connecting-ip", "true-client-ip", "x-cluster-client-ip",
                "x-forwarded-host", "x-forwarded-proto", "x-forwarded-port",
                "x-forwarded-server", "x-client-ip", "client-ip",
                "fastly-client-ip", "x-azure-clientip", "x-original-host",
                "x-host", "forwarded-for", "x-proxyuser-ip", "proxy-connection",
                "x-original-url", "x-rewrite-url", "x-envoy-external-address",
                "x-varnish", "x-amzn-trace-id", "x-some-future-forwarded-thing",
                "x-acme-client-ip", "x-acme-proxy-ip",
                // Eli BLOCK #344 blocker 2 + GAP3 42-header matrix:
                "x-remote-ip", "x-remote-addr", "remote-addr", "remote-ip",
                "real-ip", "x-originating-ip", "x-clientip", "clientip",
                "cf-connecting-ipv6", "cf-ray", "cf-ipcountry", "cf-visitor",
                "x-cache", "x-cache-hits", "age", "fly-request-id",
                "fly-client-ip", "traceparent", "tracestate", "baggage",
                "x-b3-traceid", "x-trace-id", "x-served-by", "x-backend",
                "x-upstream", "x-forwarded", "x-proxy-ip", "proxy-ip",
                "x-akamai-edgescape", "x-sucuri-id", "x-iinfo",
                "x-vercel-id", "x-netlify-id", "x-fastly-request-id",
                "x-azure-ref", "x-envoy-attempt-count", "x-unknown-future",
            ] {
                assert!(
                    !effectively_loopback(remote(peer), &headers(&[(name, "x")])),
                    "{peer} + {name} must not be effectively loopback"
                );
            }
        }
        // Dual-stack mapped peer identity normalizes to IPv4.
        assert_eq!(
            login_identity(remote("[::ffff:127.0.0.1]:1"), &headers(&[]), &[]),
            ip("127.0.0.1")
        );
        assert!(is_trusted_proxy_peer(
            "::ffff:10.0.0.5".parse().unwrap(),
            &["10.0.0.0/8".to_string()]
        ));
    }

    #[test]
    fn benign_headers_are_not_proxy_indication() {
        for name in [
            "authorization", "cookie", "x-api-key", "content-type", "origin",
            "referer", "user-agent", "x-request-id", "x-correlation-id",
            "x-omniroute-compression", "x-omniroute-stop-token",
            "accept", "host", "sec-fetch-mode", "sec-ch-ua",
            "x-stainless-lang", "anthropic-beta", "priority",
        ] {
            assert!(
                effectively_loopback(remote("127.0.0.1:1"), &headers(&[(name, "x")])),
                "{name} must not remove the direct-loopback lane"
            );
        }
    }

    #[test]
    fn every_client_header_names_lockout_identity_from_trusted_peer() {
        let peer = remote("127.0.0.1:1234");
        for name in PROXY_CLIENT_HEADERS {
            assert_eq!(
                login_identity(peer, &headers(&[(name, "203.0.113.30")]), &[]),
                ip("203.0.113.30"),
                "{name}"
            );
            assert_eq!(
                login_identity(peer, &headers(&[(name, "junk")]), &[]),
                LoginIdentity::UnparseableProxy,
                "{name} junk"
            );
        }
    }

    #[test]
    fn client_ip_trusted_ignores_spoofed_forwarded_from_untrusted_peer() {
        // History/audit client_ip must use the canonical identity:
        // an untrusted peer cannot write an arbitrary forwarded
        // value into the record, and a trusted chain resolves to
        // the entry nearest the trusted proxy, not the first.
        let h = headers(&[("x-forwarded-for", "198.51.100.99")]);
        assert_eq!(
            client_ip_trusted(remote("203.0.113.7:1"), &h, &[]).to_string(),
            "203.0.113.7"
        );
        let h = headers(&[("x-forwarded-for", "198.51.100.99, 203.0.113.9")]);
        assert_eq!(
            client_ip_trusted(remote("127.0.0.1:1"), &h, &[]).to_string(),
            "203.0.113.9"
        );
    }

    #[test]
    fn forwarded_proto_and_host_require_trusted_peer() {
        let h = headers(&[
            ("x-forwarded-proto", "https"),
            ("x-forwarded-host", "Example.COM:8443"),
        ]);
        assert_eq!(forwarded_proto(remote("127.0.0.1:1"), &h, &[]).as_deref(), Some("https"));
        assert_eq!(
            forwarded_host(remote("127.0.0.1:1"), &h, &[]).as_deref(),
            Some("example.com:8443")
        );
        assert_eq!(forwarded_proto(remote("203.0.113.7:1"), &h, &[]), None);
        assert_eq!(forwarded_host(remote("203.0.113.7:1"), &h, &[]), None);
        for bad in ["evil.com/path", "user@evil.com", "evil com", ""] {
            let h = headers(&[("x-forwarded-host", bad)]);
            assert_eq!(forwarded_host(remote("127.0.0.1:1"), &h, &[]), None, "{bad:?}");
        }
    }

    #[test]
    fn bearer_presentation_is_strict_about_whitespace() {
        let ok = |v: &str| bearer(&headers(&[("authorization", v)]));
        assert_eq!(ok("Bearer sk-1").as_deref(), Some("sk-1"));
        assert_eq!(ok("bearer  sk-1").as_deref(), Some("sk-1"));
        assert_eq!(ok("Bearer\tsk-1"), None);
        assert_eq!(ok("Bearer sk-1 extra"), None);
        assert_eq!(ok("Bearer sk-1 "), None);
        assert_eq!(ok("Bearer"), None);
        assert_eq!(ok("Basic sk-1"), None);
    }
}

#[cfg(test)]
mod ambiguous_credential_tests {
    use super::*;

    fn state_with_keys() -> (tempfile::TempDir, Arc<AppState>, String, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let user = state
            .api_keys
            .try_create("user", "user", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let admin = state
            .api_keys
            .try_create("admin", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let token = state.auth.login("CHANGEME").unwrap();
        (dir, state, user.key, admin.key, token)
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        headers
    }

    #[test]
    fn invalid_bearer_plus_valid_cookie_is_rejected_everywhere() {
        let (_dir, state, _user, _admin, token) = state_with_keys();
        let cookie = format!("omniroute_session={token}");
        let h = headers(&[("authorization", "Bearer sk-wrong"), ("cookie", &cookie)]);
        assert!(!inference_allowed(&state, &h));
        assert!(require(&state, &h).is_err());
        assert!(management_allowed(&state, &h).is_err());
        assert!(require_operator(&state, &h, "backup").is_err());
        assert_eq!(inference_requester(&state, &h), None);
        assert_eq!(actor_label(&state, &h), "invalid-credential");
        // Invalid x-api-key beside the cookie likewise decides alone.
        let h = headers(&[("x-api-key", "sk-wrong"), ("cookie", &cookie)]);
        assert!(!inference_allowed(&state, &h));
        // Cookie alone still admits; valid key plus cookie still admits.
        let h = headers(&[("cookie", &cookie)]);
        assert!(inference_allowed(&state, &h));
        assert!(management_allowed(&state, &h).is_ok());
        assert!(require_operator(&state, &h, "backup").is_ok());
    }

    #[test]
    fn admin_bearer_plus_cookie_stays_admin_scoped() {
        let (_dir, state, user, admin, token) = state_with_keys();
        let cookie = format!("omniroute_session={token}");
        let bearer = format!("Bearer {admin}");
        let h = headers(&[("authorization", &bearer), ("cookie", &cookie)]);
        assert!(management_allowed(&state, &h).is_ok());
        assert!(is_admin_key_credential(&state, &h));
        assert!(require_not_admin_key(&state, &h, "service control").is_err());
        assert!(require_operator(&state, &h, "backup").is_err());
        assert_eq!(actor_label(&state, &h), "admin-key:admin");
        // A non-admin key plus cookie gains no management access.
        let bearer = format!("Bearer {user}");
        let h = headers(&[("authorization", &bearer), ("cookie", &cookie)]);
        assert!(management_allowed(&state, &h).is_err());
        assert!(inference_allowed(&state, &h));
    }

    #[test]
    fn duplicate_credential_headers_are_ambiguous() {
        let (_dir, state, user, _admin, token) = state_with_keys();
        let bearer = format!("Bearer {user}");
        let h = headers(&[("authorization", &bearer), ("authorization", "Bearer sk-wrong")]);
        assert!(ambiguous_credentials(&h));
        assert!(!inference_allowed(&state, &h));
        assert!(management_allowed(&state, &h).is_err());
        let h = headers(&[("x-api-key", &user), ("x-api-key", &user)]);
        assert!(ambiguous_credentials(&h));
        assert!(!inference_allowed(&state, &h));
        let cookie = format!("omniroute_session={token}");
        let both = format!("{cookie}; omniroute_session=sess_other");
        let h = headers(&[("cookie", &both)]);
        assert!(ambiguous_credentials(&h));
        assert!(management_allowed(&state, &h).is_err());
        // Session Bearer plus the same session cookie is one class, fine.
        let sess = format!("Bearer {token}");
        let h = headers(&[("authorization", &sess), ("cookie", &cookie)]);
        assert!(!ambiguous_credentials(&h));
        assert!(inference_allowed(&state, &h));
        assert!(management_allowed(&state, &h).is_ok());
    }

    #[test]
    fn block8_credential_proof_matrix_rechecks_every_kind() {
        let _serial = crate::server::backup::restore_gate_test_serial();
        // Writers x gate x proof-recheck matrix, proof half
        // (Eli BLOCK8): every credential kind that can authorize
        // a gated writer is captured before authorization and
        // rechecked inside the gate; each revocation shape that
        // can land during the gate wait makes it stale, and a
        // still-current proof still acquires.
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
        let dir = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir.path().to_path_buf()));
        raw.config.api_key = Some("master-secret".into());
        let state = Arc::new(raw);
        state
            .auth
            .change_password("first-password", None, state.auth.record_generation())
            .unwrap();

        // Session: current, then stale after logout; fresh
        // session stale after a rotation evicts it (generation).
        let token = state.auth.login("first-password").unwrap();
        let proof =
            capture_management_proof(&state, &headers_with_bearer(Some(&token))).unwrap();
        assert!(matches!(proof, CredentialProof::Session { .. }));
        assert!(proof.still_current(&state));
        assert!(proof.acquire_writer_gate(&state).is_some());
        state.auth.logout(&token).unwrap();
        assert!(!proof.still_current(&state), "logout revokes the proof");
        let token = state.auth.login("first-password").unwrap();
        let proof =
            capture_operator_proof(&state, &headers_with_bearer(Some(&token))).unwrap();
        state
            .auth
            .change_password("second-password", None, state.auth.record_generation())
            .unwrap();
        assert!(!proof.still_current(&state), "rotation evicts the proof");

        // Admin key: stale after rotate (secret), demote,
        // disable, and revoke. Operator capture never yields
        // an admin (or master) proof.
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let admin_headers = headers_with_bearer(Some(&admin.key));
        assert!(capture_operator_proof(&state, &admin_headers).is_none());
        let proof = capture_management_proof(&state, &admin_headers).unwrap();
        assert!(proof.is_admin() && proof.still_current(&state));
        state.api_keys.rotate(&admin.id).unwrap().unwrap();
        assert!(!proof.still_current(&state), "rotated admin secret is stale");
        let admin = state.api_keys.reveal(&admin.id).unwrap();
        let proof =
            capture_management_proof(&state, &headers_with_bearer(Some(&admin.key))).unwrap();
        state
            .api_keys
            .update_fields(&admin.id, &serde_json::json!({"type": "standard"}))
            .unwrap();
        assert!(!proof.still_current(&state), "demoted admin is stale");
        state
            .api_keys
            .update_fields(&admin.id, &serde_json::json!({"type": "admin"}))
            .unwrap();
        let proof =
            capture_management_proof(&state, &headers_with_bearer(Some(&admin.key))).unwrap();
        state.api_keys.set_enabled(&admin.id, false).unwrap();
        assert!(!proof.still_current(&state), "disabled admin is stale");
        state.api_keys.set_enabled(&admin.id, true).unwrap();
        let proof =
            capture_management_proof(&state, &headers_with_bearer(Some(&admin.key))).unwrap();
        state.api_keys.revoke(&admin.id).unwrap();
        assert!(!proof.still_current(&state), "revoked admin is stale");

        // Master: config-static, still current across the
        // rotation + admin revocation above; never operator.
        let master_headers = headers_with_bearer(Some("master-secret"));
        assert!(capture_operator_proof(&state, &master_headers).is_none());
        let proof = capture_management_proof(&state, &master_headers).unwrap();
        assert!(matches!(proof, CredentialProof::Master { .. }));
        assert!(proof.still_current(&state));
        assert!(proof.acquire_writer_gate(&state).is_some());

        // Gate wait: a session proof queued behind the gate is
        // refused when a rotation lands inside the gated
        // section; the writer never acquires.
        let token = state.auth.login("second-password").unwrap();
        let proof =
            capture_management_proof(&state, &headers_with_bearer(Some(&token))).unwrap();
        let gate = crate::server::backup::restore_writer_gate();
        let (tx, rx) = std::sync::mpsc::channel();
        let queued_state = state.clone();
        let queued = std::thread::spawn(move || {
            let _ = tx.send(proof.acquire_writer_gate(&queued_state).is_some());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(500)).is_err(),
            "proof writer must wait out the gated section"
        );
        state
            .auth
            .change_password("third-password", None, state.auth.record_generation())
            .unwrap();
        drop(gate);
        assert!(
            !rx.recv_timeout(std::time::Duration::from_secs(90)).unwrap(),
            "stale session proof must not acquire after rotation"
        );
        queued.join().unwrap();

        // Open-dev: current only while unconfigured; the first
        // key creation closes it and stales the proof.
        let dir2 = tempfile::tempdir().unwrap();
        let mut raw = AppState::for_tests(Vec::new(), Some(dir2.path().to_path_buf()));
        raw.auth.login_enabled = false;
        let state = Arc::new(raw);
        let proof = capture_operator_proof(&state, &HeaderMap::new()).unwrap();
        assert!(matches!(proof, CredentialProof::OpenDev));
        assert!(proof.still_current(&state));
        state
            .api_keys
            .try_create("first", "default", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        assert!(!proof.still_current(&state), "first key closes open-dev");
        assert!(capture_operator_proof(&state, &HeaderMap::new()).is_none());
    }
}
