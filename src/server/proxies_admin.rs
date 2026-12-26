//! Proxy registry: stored egresses, CRUD, reachability probe, per-provider
//! assignment and the global upstream chain.
//!
//! Parity source (upstream OmniRoute v3.8.55):
//! * `src/lib/db/proxies.ts:292` `listProxies`, `:347` `createProxy`,
//!   `:433` `updateProxy`, `:800` `deleteProxyById` — the CRUD shape.
//! * `src/lib/db/proxies.ts:314` `getProxyById({includeSecrets})` and
//!   `:39` `redactProxySecrets` — a read is masked unless the caller explicitly
//!   asks for secrets; this store never has a "reveal" path at all.
//! * `src/lib/db/proxies.ts:1148` `resolveProxyForProvider` — provider-level
//!   assignment, then global.
//! * `src/lib/db/proxies/rotation.ts:928` `resolveProxyForConnectionFromRegistry`
//!   — account → provider → global precedence.
//! * `src/lib/db/proxies.ts:1` — a relay entry carries `{relayAuth}` next to the
//!   URL; here that is [`Proxy::relay_token`].
//!
//! Deliberately **not** ported (operator exclusion): the Vercel and Deno Deploy
//! relays, and the freepool/subscription system. Only the Cloudflare relay plus
//! plain `http`/`socks5` tunnels are stored here.
//!
//! Everything is a JSON file — `$DATA_DIR/proxies.json`, written with the same
//! 0600 + tmp + rename discipline as the provider-connection store. This file
//! holds proxy passwords and relay tokens, so it is secret-bearing.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock};

use crate::upstream::egress::mask_proxy_url;

/// File name inside `$DATA_DIR`.
pub const PROXY_STORE_FILE: &str = "proxies.json";

/// Probe ceilings: a proxy that cannot answer in this window is "not
/// working". Deliberately short — the probe target is a tiny 204, and a
/// dead exit must fail fast instead of holding the sequential test run
/// hostage. Dispatch timeouts never widen these (see [`probe_timeouts`]).
pub const PROBE_CONNECT_TIMEOUT_MS: u64 = 2_000;
pub const PROBE_TIMEOUT_MS: u64 = 3_000;

/// Effective probe timeouts from the caller's (dispatch) values: capped at
/// the probe ceilings, with 0 ("no timeout" in dispatch config) read as
/// the ceiling rather than as an instant or infinite probe.
fn probe_timeouts(connect_timeout_ms: u64, request_timeout_ms: u64) -> (u64, u64) {
    let request = if request_timeout_ms == 0 {
        PROBE_TIMEOUT_MS
    } else {
        request_timeout_ms.min(PROBE_TIMEOUT_MS)
    };
    let connect = if connect_timeout_ms == 0 {
        PROBE_CONNECT_TIMEOUT_MS
    } else {
        connect_timeout_ms.min(PROBE_CONNECT_TIMEOUT_MS)
    }
    .min(request);
    (connect, request)
}

/// Probe target. A 204 endpoint keeps the check cheap; the verdict
/// still validates the response shape (see [`validate_probe_response`]).
pub const DEFAULT_PROBE_URL: &str = "https://www.gstatic.com/generate_204";

/// Judge a probe response by status *and* body shape. Any 2xx/3xx used
/// to brand the exit `ok`, so a relay error page, a captive portal, or
/// a login redirect answering in place of the target distributed a
/// broken exit as Alive. Rules:
///
/// * A `generate_204` target must answer exactly `204` with an empty
///   body — anything else (a 200 HTML error page above all) is some
///   intermediary answering, not the target.
/// * A final 3xx is not proof of reachability: same-origin redirects
///   are already followed by the client, so what remains is a bounce
///   elsewhere (login, portal, relay landing page).
/// * A 2xx carrying an error shape — a JSON `error` / `success: false`
///   / `ok: false` envelope, or an HTML error/challenge page — is a
///   relay/upstream error, not a working exit.
///
/// The body itself is never echoed into the error (it is untrusted and
/// the message is persisted as `last_error`); only its shape is named.
fn validate_probe_response(
    probe_url: &str,
    status: u16,
    content_type: Option<&str>,
    body: &[u8],
    truncated: bool,
) -> Result<u16, String> {
    let expects_204 = reqwest::Url::parse(probe_url.trim())
        .map(|url| url.path().trim_end_matches('/').ends_with("/generate_204"))
        .unwrap_or(false);
    if expects_204 {
        if status == 204 && !truncated && body.iter().all(|b| b.is_ascii_whitespace()) {
            return Ok(status);
        }
        return Err(format!(
            "probe expected HTTP 204 with an empty body from the generate_204 target, \
             got HTTP {status} with {} body bytes; an error or captive page answering \
             in place of the target is not a working exit",
            body.len()
        ));
    }
    if (300..400).contains(&status) {
        return Err(format!(
            "probe got HTTP {status} redirect; a redirect (login/portal/relay landing) \
             is not proof the target is reachable through this exit"
        ));
    }
    if !(200..300).contains(&status) {
        return Err(format!("probe got HTTP {status}"));
    }
    if let Some(shape) = probe_error_shape(content_type, body) {
        return Err(format!(
            "probe got HTTP {status} with an error body ({shape}); \
             a relay/upstream error page is not a working exit"
        ));
    }
    Ok(status)
}

/// Name the error shape in a 2xx probe body, if it carries one.
fn probe_error_shape(content_type: Option<&str>, body: &[u8]) -> Option<&'static str> {
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(object) = value.as_object() {
                let has_error = object.get("error").is_some_and(|error| {
                    !error.is_null()
                        && error.as_str().is_none_or(|message| !message.trim().is_empty())
                });
                let has_errors = object
                    .get("errors")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|errors| !errors.is_empty());
                if has_error || has_errors {
                    return Some("JSON error envelope");
                }
                if object.get("success") == Some(&serde_json::Value::Bool(false))
                    || object.get("ok") == Some(&serde_json::Value::Bool(false))
                {
                    return Some("JSON success/ok=false envelope");
                }
            }
        }
    }
    let looks_html = content_type.is_some_and(|value| {
        value.to_ascii_lowercase().contains("text/html")
    }) || trimmed.starts_with('<');
    if looks_html {
        let lowered = text.to_ascii_lowercase();
        const ERROR_MARKERS: [&str; 10] = [
            "bad gateway",
            "gateway timeout",
            "origin dns error",
            "origin is unreachable",
            "web server is down",
            "relay error",
            "proxy error",
            "attention required",
            "just a moment",
            "error 1016",
        ];
        if ERROR_MARKERS.iter().any(|marker| lowered.contains(marker))
            || (lowered.contains("cloudflare") && lowered.contains("error"))
        {
            return Some("HTML error/challenge page");
        }
    }
    None
}

/// How long a successful probe stays "ok" in the masked row view. Past this
/// the derived `probe_state` is `stale`: a success from long ago is history,
/// not evidence the exit works now.
pub const PROBE_OK_TTL_MS: u64 = 24 * 60 * 60 * 1_000;
const PROBE_REFUSED: &str = "probe refused by permission gate";

/// The chain can only do what one HTTP client can do. Stated in the
/// `/v1/proxies/upstream` response instead of being implied.
pub const UPSTREAM_CHAIN_LIMITS: [&str; 3] = [
    "the chain is one hop: the HTTP client applies exactly one proxy per request, so a second-layer \
     http/socks5 tunnel cannot be nested on top of it",
    "a Cloudflare relay composes with one tunnel hop on either side (the request is addressed to \
     the relay endpoint and dialled through the tunnel), but two relays cannot nest",
    "socks5 exits need a build with the reqwest 'socks' feature; without it a socks5 record fails \
     closed at dial time instead of degrading to a direct connect",
];

/// Stored exit kind. `CfRelay` is a header-envelope relay (request addressed
/// to the relay origin, target in `x-relay-*` headers), not a tunnel, so it
/// composes with a real proxy differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProxyKind {
    #[serde(rename = "http", alias = "http_connect", alias = "https")]
    Http,
    #[serde(rename = "socks5", alias = "socks5h")]
    Socks5,
    #[serde(
        rename = "cf_relay",
        alias = "cfrelay",
        alias = "cloudflare",
        alias = "cf_worker"
    )]
    CfRelay,
}

impl ProxyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Socks5 => "socks5",
            Self::CfRelay => "cf_relay",
        }
    }

    fn is_tunnel(self) -> bool {
        matches!(self, Self::Http | Self::Socks5)
    }
}

/// One stored exit (parity: a `proxy_registry` row).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proxy {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub kind: ProxyKind,
    /// Tunnel URL (`http://host:port`, `socks5h://host:1080`) or, for
    /// `CfRelay`, the relay origin (`https://relay.example`). May carry a
    /// userinfo; the structured [`Proxy::username`]/[`Proxy::password`] fields
    /// take precedence over it when both are present.
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_token: Option<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Epoch ms of the last successful probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_ms: Option<u64>,
    /// Last probe/dial error, masked (never carries the credential).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Round-trip of the last successful probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
}

fn default_enabled() -> bool {
    true
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy")
            .field("id", &self.id)
            .field("name", &sanitize_credentialled_name(&self.name))
            .field("kind", &self.kind)
            .field("url", &crate::upstream::egress::mask_proxy_url(&self.url))
            .field("has_username", &self.username.is_some())
            .field("has_password", &self.password.is_some())
            .field("has_relay_token", &self.relay_token.is_some())
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

impl Proxy {
    /// The URL this record actually dials: the stored `url` with the structured
    /// credentials spliced in when they were given separately.
    ///
    /// Fails closed on an unparsable URL rather than returning the raw string,
    /// so a hand-edited store entry cannot reach a client builder.
    pub fn dial_url(&self) -> Result<String, String> {
        let raw = self.url.trim();
        if raw.is_empty() {
            return Err("proxy URL is empty".to_string());
        }
        if self.kind == ProxyKind::CfRelay {
            let parsed = reqwest::Url::parse(raw).map_err(|e| format!("invalid relay URL: {e}"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(format!(
                    "relay origin must be http(s), got '{}'",
                    parsed.scheme()
                ));
            }
            if parsed.host_str().filter(|h| !h.is_empty()).is_none() {
                return Err("relay origin has no host".to_string());
            }
            return Ok(raw.trim_end_matches('/').to_string());
        }
        let mut parsed = reqwest::Url::parse(raw).map_err(|e| format!("invalid proxy URL: {e}"))?;
        if let Some(user) = self.username.as_deref().filter(|u| !u.is_empty()) {
            parsed
                .set_username(user)
                .map_err(|_| "proxy username cannot be encoded in the URL".to_string())?;
            if let Some(password) = self.password.as_deref() {
                parsed
                    .set_password(Some(password))
                    .map_err(|_| "proxy password cannot be encoded in the URL".to_string())?;
            }
        }
        Ok(parsed.to_string())
    }

    /// Operator-facing view: credentials replaced by booleans, URL masked with
    /// [`mask_proxy_url`]. This is the only shape a `GET` may return. A stored
    /// name that is (or contains) a credentialled URL is sanitized here even
    /// if it reached the store before [`Proxy::normalize`] rejected such
    /// names, so a legacy row can never echo its password back.
    pub fn masked(&self) -> serde_json::Value {
        self.masked_view(None)
    }

    /// [`Proxy::masked`] plus the persisted probe metadata for this record.
    /// Probe state is derived, not just replayed: an `ok` older than
    /// [`PROBE_OK_TTL_MS`] reads as `stale`, and a later non-ok probe
    /// supersedes an older success.
    fn masked_view(&self, meta: Option<&ProbeMeta>) -> serde_json::Value {
        let masked_url = self
            .dial_url()
            .map(|url| mask_proxy_url(&url))
            .unwrap_or_else(|_| mask_proxy_url(&self.url));
        let probe_state = self.probe_state_at(meta, now_ms());
        // Legacy rows have no probe metadata; their only probe timestamp is
        // the last success, and only when no failure superseded it.
        let last_probe_ms = meta.map(|meta| meta.last_probe_ms).or_else(|| {
            self.last_error
                .is_none()
                .then_some(self.last_ok_ms)
                .flatten()
        });
        serde_json::json!({
            "id": self.id,
            "name": sanitize_credentialled_name(&self.name),
            "kind": self.kind.as_str(),
            "url": masked_url,
            "enabled": self.enabled,
            "last_ok_ms": self.last_ok_ms,
            "last_error": self.last_error,
            "latency_ms": self.latency_ms,
            "last_probe_ms": last_probe_ms,
            "last_probe_state": meta.map(|meta| meta.state.as_str()),
            "probe_state": probe_state,
            "probe_ok": probe_state == "ok",
            "probe_stale": probe_state == "stale",
            "probe_ok_ttl_ms": PROBE_OK_TTL_MS,
            "last_probe_target_url": meta.and_then(|meta| meta.target_url.as_deref()),
            "last_probe_target_host": meta.and_then(|meta| meta.target_host.as_deref()),
            "last_probe_exit_host": meta.and_then(|meta| meta.exit_host.as_deref()),
            "last_probe_exit_ip": meta.and_then(|meta| meta.exit_ip.as_deref()),
            "last_probe_chain_proxy_id": meta.and_then(|meta| meta.chain_proxy_id.as_deref()),
            "last_probe_detail": meta.and_then(|meta| meta.detail.as_deref()),
            "has_username": self.username.as_deref().is_some_and(|u| !u.is_empty()),
            "has_password": self.password.is_some(),
            "has_relay_token": self.relay_token.is_some(),
        })
    }

    /// The probe verdict as it stands at `now_ms`: the persisted state, with
    /// an expired success demoted to `stale`. Rows probed before probe
    /// metadata existed derive from `last_ok_ms` / `last_error` alone.
    fn probe_state_at(&self, meta: Option<&ProbeMeta>, now_ms: u64) -> String {
        if let Some(meta) = meta {
            if meta.state == "ok" && now_ms.saturating_sub(meta.last_probe_ms) > PROBE_OK_TTL_MS {
                return "stale".to_string();
            }
            return meta.state.clone();
        }
        if self.last_error.is_some() {
            return "failed".to_string();
        }
        match self.last_ok_ms {
            Some(last_ok_ms) if now_ms.saturating_sub(last_ok_ms) > PROBE_OK_TTL_MS => {
                "stale".to_string()
            }
            Some(_) => "ok".to_string(),
            None => "never_probed".to_string(),
        }
    }

    /// Reject a record that cannot be dialled, and normalize the fields that
    /// have an obvious canonical form (trimmed URL, generated id).
    pub fn normalize(&mut self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            self.id = format!("proxy-{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        } else {
            self.id = self.id.trim().to_string();
        }
        if self.name.trim().is_empty() {
            self.name = self.id.clone();
        } else {
            self.name = self.name.trim().to_string();
        }
        // A name is echoed in every list/log line, so it must never carry
        // credentials. This catches a pasted proxy URL used as the name and
        // the batch-add path, where the name is "<prefix> <n>" and a
        // credentialled URL pasted as the prefix would otherwise be stored
        // (and displayed) with its password. The error never echoes the name.
        if contains_credentialled_url(&self.name) {
            return Err(
                "name must not contain a credentialled URL (scheme://user:pass@host); \
                 use a plain label as the name (or batch name prefix) and put \
                 credentials in the url/username/password fields"
                    .to_string(),
            );
        }
        if contains_credentialled_url(&self.id) {
            return Err(
                "id must not contain a credentialled URL (scheme://user:pass@host)".to_string(),
            );
        }
        for (label, value) in [
            ("name", Some(self.name.as_str())),
            ("username", self.username.as_deref()),
            ("relay_token", self.relay_token.as_deref()),
            ("url", Some(self.url.as_str())),
        ] {
            if let Some(value) = value {
                reject_controls(label, value)?;
            }
        }
        if let Some(password) = self.password.as_deref() {
            // A password may contain anything printable; it still may not be a
            // header/file injection.
            if password.contains(['\r', '\n', '\0']) {
                return Err("password must not contain CR/LF/NUL".to_string());
            }
        }
        self.url = self.url.trim().to_string();
        self.username = self.username.take().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
        self.relay_token = self
            .relay_token
            .take()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        self.password = self.password.take().filter(|p| !p.is_empty());

        match self.kind {
            ProxyKind::Http | ProxyKind::Socks5 => {
                if self.relay_token.is_some() {
                    return Err("relay_token only applies to a cf_relay proxy".to_string());
                }
                if self.password.is_some() && self.username.is_none() {
                    return Err("password given without a username".to_string());
                }
                if let Some(user) = self.username.as_deref() {
                    if user.contains([':', '@', '/']) {
                        return Err("username must not contain ':', '@' or '/'".to_string());
                    }
                }
                let normalized = validate_proxy_url_of(Some(&self.url))?
                    .ok_or_else(|| "proxy URL is empty".to_string())?;
                // A declared kind that contradicts the scheme would silently
                // dial the other transport; refuse it here.
                let scheme = reqwest::Url::parse(&normalized)
                    .map_err(|e| format!("invalid proxy URL: {e}"))?
                    .scheme()
                    .to_ascii_lowercase();
                let scheme_matches = match self.kind {
                    ProxyKind::Http => matches!(scheme.as_str(), "http" | "https"),
                    ProxyKind::Socks5 => matches!(scheme.as_str(), "socks5" | "socks5h"),
                    ProxyKind::CfRelay => false,
                };
                if !scheme_matches {
                    return Err(format!(
                        "kind '{}' does not match the URL scheme '{scheme}'",
                        self.kind.as_str()
                    ));
                }
                self.url = normalized;
            }
            ProxyKind::CfRelay => {
                if self.username.is_some() || self.password.is_some() {
                    return Err("a cf_relay proxy authenticates with relay_token, not user:pass".to_string());
                }
                // Reuse the tunnel validator's control-char guard, then apply
                // the relay's own rule: an http(s) origin.
                validate_proxy_url_of(Some(&self.url))?;
                let parsed =
                    reqwest::Url::parse(&self.url).map_err(|e| format!("invalid relay URL: {e}"))?;
                if !matches!(parsed.scheme(), "http" | "https") {
                    return Err("relay origin must be http(s)".to_string());
                }
                if parsed.host_str().filter(|h| !h.is_empty()).is_none() {
                    return Err("relay origin has no host".to_string());
                }
                if parsed.query().is_some() {
                    return Err("relay origin must not carry a query string".to_string());
                }
                self.url = self.url.trim_end_matches('/').to_string();
            }
        }
        Ok(())
    }
}

fn reject_controls(label: &str, value: &str) -> Result<(), String> {
    for ch in value.chars() {
        match ch {
            '\r' | '\n' | '\0' => return Err(format!("{label} must not contain CR/LF/NUL")),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                return Err(format!("{label} must not contain control char U+{:04X}", c as u32))
            }
            _ => {}
        }
    }
    Ok(())
}

/// Spans of `scheme://authority` in `text` whose authority carries userinfo
/// (`scheme://user:pass@host`), as `(start, end)` byte ranges covering the
/// scheme and authority only. The authority ends at the first `/`, `?`, `#`
/// or whitespace, so a batch name like `socks5://user:pass@host 1` and an
/// embedded URL in a longer label are both found, while an `@` in a path or
/// query (`http://host/@user`) is not userinfo and does not match.
fn credentialled_url_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find("://") {
        let colon = search_from + offset;
        // Scheme: ALPHA *( ALPHA / DIGIT / "+" / "-" / "." ) before "://".
        let mut scheme_start = colon;
        while scheme_start > 0 {
            let byte = bytes[scheme_start - 1];
            if byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.') {
                scheme_start -= 1;
            } else {
                break;
            }
        }
        let scheme = &text[scheme_start..colon];
        let authority_start = colon + 3;
        let mut authority_end = authority_start;
        while authority_end < bytes.len() {
            let byte = bytes[authority_end];
            if byte.is_ascii_whitespace() || matches!(byte, b'/' | b'?' | b'#') {
                break;
            }
            authority_end += 1;
        }
        let authority = &text[authority_start..authority_end];
        if !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && authority.contains('@')
        {
            // The span runs through path/query/fragment too: a
            // credentialled URL's path can carry tokens, and
            // sanitizing only the authority left it in the name.
            let mut span_end = authority_end;
            while span_end < bytes.len() && !bytes[span_end].is_ascii_whitespace() {
                span_end += 1;
            }
            spans.push((scheme_start, span_end));
            search_from = span_end.max(colon + 3);
        } else {
            search_from = authority_end.max(colon + 3);
        }
    }
    spans
}

fn contains_credentialled_url(text: &str) -> bool {
    !credentialled_url_spans(text).is_empty()
}

/// `text` with every credentialled URL replaced by its masked form
/// ([`mask_proxy_url`], which drops the userinfo and masks the host). For
/// stored rows that predate the `normalize` rejection: the read path
/// sanitizes instead of echoing the password, and the suffix a batch name
/// carries (`… 1`) survives so rows stay tellable apart.
fn sanitize_credentialled_name(text: &str) -> String {
    let spans = credentialled_url_spans(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut sanitized = String::with_capacity(text.len());
    let mut copied_to = 0;
    for (start, end) in spans {
        sanitized.push_str(&text[copied_to..start]);
        let masked = mask_proxy_url(&text[start..end]);
        if masked == "<unparsable-proxy>" {
            // Unknown scheme: keep the scheme, drop everything after it.
            let scheme = text[start..end].split("://").next().unwrap_or("proxy");
            sanitized.push_str(&format!("{scheme}://***@***"));
        } else {
            sanitized.push_str(&masked);
        }
        copied_to = end;
    }
    sanitized.push_str(&text[copied_to..]);
    sanitized
}

/// Control-char guard shared with the per-account proxy field
/// (`providers_admin::validate_proxy_url_of`), so a URL typed into either
/// surface follows the same rules.
fn validate_proxy_url_of(url: Option<&str>) -> Result<Option<String>, String> {
    crate::server::providers_admin::validate_proxy_url_of(url)
}

/// Apply a PATCH body to a record in place (absent keys unchanged,
/// `null` clears a credential). Shared by the store write and the
/// handler's pre-write internal-dial gate, so both judge the same
/// candidate record.
fn apply_proxy_patch(proxy: &mut Proxy, body: &serde_json::Value) -> Result<(), String> {
    apply_string(body, "name", &mut proxy.name);
    apply_string(body, "url", &mut proxy.url);
    apply_opt_string(body, "username", &mut proxy.username);
    apply_opt_string(body, "password", &mut proxy.password);
    apply_opt_string(body, "relay_token", &mut proxy.relay_token);
    if let Some(kind) = body.get("kind") {
        proxy.kind =
            serde_json::from_value(kind.clone()).map_err(|e| format!("invalid kind: {e}"))?;
    }
    if let Some(enabled) = body.get("enabled") {
        proxy.enabled = enabled
            .as_bool()
            .ok_or_else(|| "enabled must be a boolean".to_string())?;
    }
    Ok(())
}

/// The dial identity of a pool record: what actually gets connected
/// to, with which credentials. A rename or enable toggle is not a
/// retarget; any of these changing is.
fn proxy_dial_identity(
    proxy: &Proxy,
) -> (ProxyKind, &str, Option<&str>, Option<&str>, Option<&str>) {
    (
        proxy.kind,
        proxy.url.as_str(),
        proxy.username.as_deref(),
        proxy.password.as_deref(),
        proxy.relay_token.as_deref(),
    )
}

/// The global/upstream chain: one stored proxy every request tunnels through
/// first (parity shape: the per-provider `enabled` flag + stored config of
/// `src/app/api/upstream-proxy/[providerId]/route.ts:28-35`, widened to a single
/// gateway-wide hop).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamChain {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_id: Option<String>,
}

/// Persisted probe metadata for one record, keyed by proxy id in
/// [`StoreFile::probe_meta`]. Kept beside the rows rather than on [`Proxy`]
/// so the row shape (and every struct literal that builds one) is unchanged;
/// the masked view merges it in. `last_probe_ms` is what lets a stale
/// success expire instead of reading `ok` forever.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ProbeMeta {
    pub(crate) last_probe_ms: u64,
    /// `ok`, `failed`, `proxies_disabled`, `record_disabled`,
    /// `chain_disabled`, `chain_unavailable`, `chain_incompatible`,
    /// `chain_failed` or `path_failed` — see [`ProxyStore::probe`].
    pub(crate) state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) target_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) exit_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) chain_proxy_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
}

/// The on-disk document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoreFile {
    #[serde(default)]
    pub(crate) proxies: Vec<Proxy>,
    /// provider id → proxy id, the provider-level tier.
    #[serde(default)]
    pub(crate) provider_proxies: BTreeMap<String, String>,
    /// connection id → proxy id, the account-level tier. This is how a
    /// Cloudflare relay pins one account: a relay has no tunnel URL to
    /// copy onto the connection's `proxy_url`, so the pin references the
    /// stored record (token included) by id instead.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) account_proxies: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) upstream: UpstreamChain,
    /// Master proxy switch (TS `proxyEnabled`). Assignments stay stored
    /// while off; egress resolution dials direct until re-enabled.
    #[serde(default = "default_true")]
    pub(crate) proxies_enabled: bool,
    /// Probe metadata by proxy id. Additive: older documents load with an
    /// empty map, older binaries ignore the field.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) probe_meta: BTreeMap<String, ProbeMeta>,
}

fn default_true() -> bool {
    true
}

impl Default for StoreFile {
    fn default() -> Self {
        Self {
            proxies: Vec::new(),
            provider_proxies: BTreeMap::new(),
            account_proxies: BTreeMap::new(),
            upstream: UpstreamChain::default(),
            proxies_enabled: true,
            probe_meta: BTreeMap::new(),
        }
    }
}

impl StoreFile {
    fn upsert(&mut self, proxy: Proxy) -> Option<Proxy> {
        match self.proxies.iter().position(|p| p.id == proxy.id) {
            Some(pos) => Some(std::mem::replace(&mut self.proxies[pos], proxy)),
            None => {
                self.proxies.push(proxy);
                None
            }
        }
    }

    fn get(&self, id: &str) -> Option<&Proxy> {
        self.proxies.iter().find(|p| p.id == id)
    }
}

/// `$DATA_DIR/proxies.json` plus the cached clients built from it.
///
/// The cache exists because reqwest bakes a proxy into the `Client`: rebuilding
/// one per request for the "tunnel everything" chain would drop connection
/// reuse on every call. Any mutation clears it.
pub struct ProxyStore {
    inner: RwLock<StoreFile>,
    /// Serialises mutations. Each one snapshots, persists, then swaps the
    /// in-memory copy; without this lock two concurrent writers snapshot the
    /// same base and the later swap silently drops the earlier update.
    write_lock: Mutex<()>,
    path: std::path::PathBuf,
    clients: RwLock<HashMap<String, reqwest::Client>>,
    /// Boot load verdict (surfaced on `GET /v1/proxies` so a lost
    /// registry/chain is never silent), revisable by a restore
    /// reload that lands a valid document.
    health: crate::StoreHealth,
}

impl std::fmt::Debug for ProxyStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self
            .inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .proxies
            .len();
        write!(formatter, "ProxyStore({count} proxies)")
    }
}

pub(crate) fn validate_store_document(text: &str) -> Result<(), String> {
    parse_store_file(text).map(|_| ())
}

fn parse_store_file(text: &str) -> Result<StoreFile, String> {
    // A bare `[]` deserialises into the struct as all-defaults; the document
    // is an object, and anything else is corruption, not an empty registry.
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| e.to_string())?;
    if !value.is_object() {
        return Err("proxy store document is not an object".to_string());
    }
    let mut file: StoreFile = serde_json::from_value(value).map_err(|e| e.to_string())?;
    // Stored rows bypass `normalize` on load, so a credentialled-URL name
    // written before that rejection existed would otherwise be echoed by
    // every read and re-persisted forever. Sanitize on the way in; the next
    // mutation writes the cleaned name back. The masked view sanitizes too,
    // for records that never went through this path.
    for proxy in &mut file.proxies {
        proxy.name = sanitize_credentialled_name(&proxy.name);
    }
    Ok(file)
}

/// Move a corrupt store aside byte-for-byte, never clobbering an earlier
/// quarantine. The file holds proxy credentials, so the quarantined copy is
/// tightened to 0600 on unix.
fn parse_store_file_salvage(text: &str) -> Result<(StoreFile, usize), String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| e.to_string())?;
    let Some(object) = value.as_object() else {
        return Err("proxy store document is not an object".to_string());
    };
    let mut dropped = 0usize;
    let mut file = StoreFile::default();
    if let Some(rows) = object.get("proxies") {
        match rows.as_array() {
            Some(rows) => {
                let mut seen = std::collections::HashSet::new();
                for row in rows {
                    match serde_json::from_value::<Proxy>(row.clone()) {
                        Ok(mut proxy)
                            if !proxy.id.trim().is_empty()
                                && seen.insert(proxy.id.clone()) =>
                        {
                            proxy.name = sanitize_credentialled_name(&proxy.name);
                            file.proxies.push(proxy);
                        }
                        _ => dropped += 1,
                    }
                }
            }
            None => dropped += 1,
        }
    }
    macro_rules! salvage_field {
        ($field:ident, $key:literal) => {
            if let Some(raw) = object.get($key) {
                match serde_json::from_value(raw.clone()) {
                    Ok(parsed) => file.$field = parsed,
                    Err(_) => dropped += 1,
                }
            }
        };
    }
    salvage_field!(provider_proxies, "provider_proxies");
    salvage_field!(account_proxies, "account_proxies");
    salvage_field!(upstream, "upstream");
    salvage_field!(proxies_enabled, "proxies_enabled");
    salvage_field!(probe_meta, "probe_meta");
    Ok((file, dropped))
}

fn quarantine_corrupt(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    let stamp = now_ms();
    for attempt in 0..100 {
        let suffix = if attempt == 0 {
            format!("corrupt-{stamp}")
        } else {
            format!("corrupt-{stamp}-{attempt}")
        };
        let target = path.with_extension(format!("json.{suffix}"));
        if target.exists() {
            continue;
        }
        std::fs::rename(path, &target)
            .map_err(|e| format!("could not move {} aside: {e}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &target,
                std::fs::Permissions::from_mode(0o600),
            );
        }
        return Ok(target);
    }
    Err("no free quarantine file name".to_string())
}

/// Unknown/future fields in the on-disk document, labelled by
/// location (`future`, `proxies[].future`, `upstream.future`,
/// `probe_meta[].future`). A typed rewrite would silently drop
/// them, so `persist` refuses while any are present — the file
/// stays byte-identical until the operator removes them or
/// upgrades. Unreadable/non-object documents report none: load
/// already quarantined or write-blocked those.
fn unknown_proxy_store_fields(path: &std::path::Path) -> Vec<String> {
    const TOP: &[&str] = &[
        "proxies", "provider_proxies", "account_proxies", "upstream",
        "proxies_enabled", "probe_meta",
    ];
    const PROXY: &[&str] = &[
        "id", "name", "kind", "url", "username", "password",
        "relay_token", "enabled", "last_ok_ms", "last_error",
        "latency_ms",
    ];
    const UPSTREAM: &[&str] = &["enabled", "proxy_id"];
    const PROBE_META: &[&str] = &[
        "last_probe_ms", "state", "target_url", "target_host",
        "exit_host", "exit_ip", "chain_proxy_id", "detail",
    ];
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(object)) =
        serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Vec::new();
    };
    let mut unknown: Vec<String> = Vec::new();
    let mut collect = |label: String, known: &[&str], key: &str| {
        if !known.contains(&key) && !unknown.contains(&label) {
            unknown.push(label);
        }
    };
    for key in object.keys() {
        collect(key.clone(), TOP, key);
    }
    if let Some(rows) = object.get("proxies").and_then(|v| v.as_array()) {
        for row in rows.iter().filter_map(|r| r.as_object()) {
            for key in row.keys() {
                collect(format!("proxies[].{key}"), PROXY, key);
            }
        }
    }
    if let Some(upstream) = object.get("upstream").and_then(|v| v.as_object()) {
        for key in upstream.keys() {
            collect(format!("upstream.{key}"), UPSTREAM, key);
        }
    }
    if let Some(meta) = object.get("probe_meta").and_then(|v| v.as_object()) {
        for row in meta.values().filter_map(|v| v.as_object()) {
            for key in row.keys() {
                collect(format!("probe_meta[].{key}"), PROBE_META, key);
            }
        }
    }
    unknown.truncate(16);
    unknown
}

impl ProxyStore {
    pub fn new(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join(PROXY_STORE_FILE);
        // Missing is a legitimate first run. Anything else unreadable —
        // corrupt, empty, wrong shape, permission error — must never be
        // silently treated as empty and then overwritten by the first
        // mutation: that destroys recoverable proxy credentials,
        // assignments, and the upstream chain. Corrupt documents are
        // quarantined byte-for-byte; if quarantine is impossible, writes
        // are blocked until an operator repairs the file.
        let (file, load_error, write_blocked) = match crate::read_regular_file_to_string(&path) {
            Ok(text) => match parse_store_file_salvage(&text) {
                Ok((file, 0)) => (file, None, false),
                Ok((file, dropped)) if crate::read_only_mode() => (
                    file,
                    Some(format!(
                        "proxies.json had {dropped} invalid/duplicate record(s); salvaged the rest in memory, read-only mode left the original untouched"
                    )),
                    true,
                ),
                Ok((file, dropped)) => match quarantine_corrupt(&path) {
                    Ok(quarantined) => {
                        let payload = serde_json::to_string_pretty(&file)
                            .map_err(|e| e.to_string())
                            .and_then(|text| {
                                crate::server::providers_admin::write_private_json(&path, &text)
                                    .map_err(|e| e.to_string())
                            });
                        match payload {
                            Ok(()) => (
                                file,
                                Some(format!(
                                    "proxies.json had {dropped} invalid/duplicate record(s); salvaged the rest, original quarantined to {}",
                                    quarantined.display()
                                )),
                                false,
                            ),
                            Err(e) => (
                                file,
                                Some(format!(
                                    "proxies.json had {dropped} invalid/duplicate record(s); salvaged the rest in memory, original quarantined to {}, but persisting the salvaged records failed ({e}); writes blocked",
                                    quarantined.display()
                                )),
                                true,
                            ),
                        }
                    }
                    Err(quarantine_error) => (
                        file,
                        Some(format!(
                            "proxies.json had {dropped} invalid/duplicate record(s); salvaged the rest in memory but quarantine failed ({quarantine_error}); writes blocked"
                        )),
                        true,
                    ),
                },
                Err(error) if crate::read_only_mode() => (
                    StoreFile::default(),
                    Some(format!(
                        "proxies.json is corrupt ({error}); read-only mode left it untouched"
                    )),
                    true,
                ),
                Err(error) => match quarantine_corrupt(&path) {
                    Ok(quarantined) => {
                        tracing::error!(
                            path = %path.display(),
                            quarantined = %quarantined.display(),
                            %error,
                            "proxy store is corrupt; quarantined and starting empty"
                        );
                        (
                            StoreFile::default(),
                            Some(format!(
                                "proxies.json was corrupt ({error}); original quarantined to {}",
                                quarantined.display()
                            )),
                            false,
                        )
                    }
                    Err(quarantine_error) => {
                        tracing::error!(
                            path = %path.display(),
                            %error,
                            %quarantine_error,
                            "proxy store is corrupt and could not be quarantined; writes blocked"
                        );
                        (
                            StoreFile::default(),
                            Some(format!(
                                "proxies.json is corrupt ({error}) and could not be quarantined ({quarantine_error}); proxy writes are blocked until it is repaired"
                            )),
                            true,
                        )
                    }
                },
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (StoreFile::default(), None, false)
            }
            Err(error) => {
                tracing::error!(
                    path = %path.display(),
                    %error,
                    "proxy store could not be read; writes blocked"
                );
                (
                    StoreFile::default(),
                    Some(format!(
                        "proxies.json could not be read ({error}); proxy writes are blocked until it is repaired"
                    )),
                    true,
                )
            }
        };
        Self {
            inner: RwLock::new(file),
            write_lock: Mutex::new(()),
            path,
            clients: RwLock::new(HashMap::new()),
            health: crate::StoreHealth::new(load_error, write_blocked),
        }
    }

    /// Why the on-disk document did not load, if it did not.
    pub fn load_error(&self) -> Option<String> {
        self.health.load_error()
    }

    fn ensure_writable(&self) -> Result<(), String> {
        match self.health.persist_blocked("proxy store is not writable") {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn lock_writes(
        &self,
    ) -> (
        crate::server::admin::GateApplyGuard,
        std::sync::MutexGuard<'_, ()>,
    ) {
        let gate = crate::server::admin::gate_apply_lock();
        let guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        (gate, guard)
    }

    fn snapshot(&self) -> StoreFile {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Atomic, 0600 write. Credentials live in this file, so a rename is the
    /// only acceptable update path: a half-written store would lose them.
    fn persist(&self, file: &StoreFile) -> Result<(), String> {
        self.ensure_writable()?;
        // Unknown/future fields on disk (top-level, proxies[],
        // upstream, probe_meta.*) would be dropped by this typed
        // rewrite; refuse instead, like the sibling stores (GAP6 G2).
        let unknown = unknown_proxy_store_fields(&self.path);
        if !unknown.is_empty() {
            return Err(crate::unknown_fields_persist_error(
                PROXY_STORE_FILE,
                &unknown,
            ));
        }
        let payload = serde_json::to_string_pretty(file)
            .map_err(|e| format!("could not serialise proxy store: {e}"))?;
        crate::server::providers_admin::write_private_json(&self.path, &payload)
            .map_err(|e| format!("could not persist proxy store: {e}"))?;
        self.clients
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        Ok(())
    }

    /// Every record, unmasked. Only the egress layer may use this: it needs the
    /// credentials to dial.
    pub fn reload(&self) {
        let _guard = self.lock_writes();
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => match serde_json::from_str::<StoreFile>(&text) {
                Ok(value) => {
                    *self.inner.write().unwrap_or_else(|e| e.into_inner()) = value;
                    self.clients.write().unwrap_or_else(|e| e.into_inner()).clear();
                    self.health.clear_after_reload();
                }
                Err(e) => self.health.block_after_reload(format!(
                    "proxies.json is corrupt ({e}); writes blocked"
                )),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
                self.clients.write().unwrap_or_else(|e| e.into_inner()).clear();
                self.health.clear_after_reload();
            }
            Err(e) => self.health.block_after_reload(format!(
                "proxies.json cannot be read ({e}); writes blocked"
            )),
        }
    }

    pub fn all_unmasked(&self) -> Vec<Proxy> {
        self.snapshot().proxies
    }

    /// Every record as the masked JSON a `GET` may return.
    pub fn list_masked(&self) -> Vec<serde_json::Value> {
        let file = self.snapshot();
        file.proxies
            .iter()
            .map(|proxy| proxy.masked_view(file.probe_meta.get(&proxy.id)))
            .collect()
    }

    /// One record as masked JSON, with its probe metadata merged in.
    pub fn masked_record(&self, proxy: &Proxy) -> serde_json::Value {
        let file = self.snapshot();
        proxy.masked_view(file.probe_meta.get(&proxy.id))
    }

    pub fn get(&self, id: &str) -> Option<Proxy> {
        self.snapshot().get(id).cloned()
    }

    /// Insert or replace. The record is normalized (id generated when absent,
    /// URL validated) before it is stored; a rejected record leaves the store
    /// untouched.
    pub fn upsert(&self, proxy: Proxy) -> Result<Proxy, String> {
        let _guard = self.lock_writes();
        self.upsert_locked(proxy)
    }

    fn upsert_locked(&self, mut proxy: Proxy) -> Result<Proxy, String> {
        self.ensure_writable()?;
        proxy.normalize()?;
        let mut file = self.snapshot();
        // A probe verdict describes the exit that was dialled. If the exit
        // identity changed, the old verdict must not ride along onto the new
        // one; a rename or enable toggle keeps it.
        if let Some(existing) = file.get(&proxy.id) {
            let exit_changed = existing.kind != proxy.kind
                || existing.url != proxy.url
                || existing.username != proxy.username
                || existing.password != proxy.password
                || existing.relay_token != proxy.relay_token;
            if exit_changed {
                proxy.last_ok_ms = None;
                proxy.last_error = None;
                proxy.latency_ms = None;
                file.probe_meta.remove(&proxy.id);
            }
        }
        file.upsert(proxy.clone());
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(proxy)
    }

    /// Partial update. Absent keys are left alone; `null` on `password` /
    /// `username` / `relay_token` clears that credential, which is the only way
    /// to remove one without deleting the record.
    pub fn patch(&self, id: &str, body: &serde_json::Value) -> Result<Proxy, String> {
        let _guard = self.lock_writes();
        let mut proxy = self
            .get(id)
            .ok_or_else(|| format!("proxy '{id}' not found"))?;
        apply_proxy_patch(&mut proxy, body)?;
        proxy.id = id.to_string();
        self.upsert_locked(proxy)
    }

    /// Remove a record and every reference to it: a provider assignment that
    /// outlived its proxy would fail every request for that provider closed.
    /// Returns the providers that were unassigned and whether the global chain
    /// was disabled.
    pub fn remove(&self, id: &str) -> Result<(bool, Vec<String>, bool), String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let mut file = self.snapshot();
        let before = file.proxies.len();
        file.proxies.retain(|p| p.id != id);
        let removed = file.proxies.len() != before;
        if !removed {
            return Ok((false, Vec::new(), false));
        }
        let unassigned: Vec<String> = file
            .provider_proxies
            .iter()
            .filter(|(_, proxy_id)| proxy_id.as_str() == id)
            .map(|(provider, _)| provider.clone())
            .collect();
        for provider in &unassigned {
            file.provider_proxies.remove(provider);
        }
        file.account_proxies.retain(|_, proxy_id| proxy_id != id);
        file.probe_meta.remove(id);
        let mut chain_disabled = false;
        if file.upstream.proxy_id.as_deref() == Some(id) {
            file.upstream = UpstreamChain::default();
            chain_disabled = true;
        }
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok((true, unassigned, chain_disabled))
    }

    pub fn proxies_enabled(&self) -> bool {
        self.snapshot().proxies_enabled
    }

    pub fn set_proxies_enabled(&self, enabled: bool) -> Result<bool, String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let mut file = self.snapshot();
        file.proxies_enabled = enabled;
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(enabled)
    }

    pub fn provider_proxy(&self, provider: &str) -> Option<String> {
        self.snapshot().provider_proxies.get(provider).cloned()
    }

    pub fn provider_assignments(&self) -> BTreeMap<String, String> {
        self.snapshot().provider_proxies
    }

    /// Assign (or, with `None`, clear) a provider's proxy. The proxy must exist,
    /// so an assignment can never be born dangling.
    pub fn set_provider_proxy(&self, provider: &str, proxy_id: Option<&str>) -> Result<(), String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let provider = provider.trim();
        if provider.is_empty() {
            return Err("provider is required".to_string());
        }
        reject_controls("provider", provider)?;
        let mut file = self.snapshot();
        match proxy_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                if file.get(id).is_none() {
                    return Err(format!("proxy '{id}' not found"));
                }
                file.provider_proxies.insert(provider.to_string(), id.to_string());
            }
            None => {
                file.provider_proxies.remove(provider);
            }
        }
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(())
    }

    pub fn account_proxy(&self, connection_id: &str) -> Option<String> {
        self.snapshot().account_proxies.get(connection_id).cloned()
    }

    pub fn account_assignments(&self) -> BTreeMap<String, String> {
        self.snapshot().account_proxies
    }

    /// Assign (or, with `None`, clear) one connection's stored-proxy pin.
    /// The proxy must exist, so a pin can never be born dangling. Any kind
    /// may pin an account; relays are the case `proxy_url` cannot express.
    pub fn set_account_proxy(
        &self,
        connection_id: &str,
        proxy_id: Option<&str>,
    ) -> Result<(), String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let connection_id = connection_id.trim();
        if connection_id.is_empty() {
            return Err("connection_id is required".to_string());
        }
        reject_controls("connection_id", connection_id)?;
        let mut file = self.snapshot();
        match proxy_id.map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                if file.get(id).is_none() {
                    return Err(format!("proxy '{id}' not found"));
                }
                file.account_proxies
                    .insert(connection_id.to_string(), id.to_string());
            }
            None => {
                file.account_proxies.remove(connection_id);
            }
        }
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(())
    }

    pub fn upstream(&self) -> UpstreamChain {
        self.snapshot().upstream
    }

    /// Enable/disable the global chain. Enabling without a proxy id, or with an
    /// id that does not exist, is refused: an enabled chain that resolves to
    /// nothing would fail every request closed with a confusing message.
    pub fn set_upstream(&self, chain: UpstreamChain) -> Result<UpstreamChain, String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let mut file = self.snapshot();
        // One canonical identity in both branches: a padded id is
        // the trimmed record, and whitespace-only is no id. Storing
        // the padding in the disabled branch would let a later
        // enable judge a different spelling than the one written.
        let proxy_id = chain
            .proxy_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string);
        if chain.enabled {
            let id = proxy_id
                .as_deref()
                .ok_or_else(|| "an enabled upstream chain needs a proxy_id".to_string())?;
            if file.get(id).is_none() {
                return Err(format!("proxy '{id}' not found"));
            }
            file.upstream = UpstreamChain {
                enabled: true,
                proxy_id: Some(id.to_string()),
            };
        } else {
            file.upstream = UpstreamChain {
                enabled: false,
                proxy_id,
            };
        }
        self.persist(&file)?;
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(self.upstream())
    }

    /// Record a probe outcome on the stored row.
    pub fn record_probe(
        &self,
        id: &str,
        outcome: Result<u64, String>,
    ) -> Result<Option<Proxy>, String> {
        let (state, branding) = match &outcome {
            Ok(latency_ms) => ("ok", ProbeBranding::Success(*latency_ms)),
            Err(error) => ("failed", ProbeBranding::Failure(error.clone())),
        };
        let meta = ProbeMeta {
            last_probe_ms: now_ms(),
            state: state.to_string(),
            target_url: None,
            target_host: None,
            exit_host: None,
            exit_ip: None,
            chain_proxy_id: None,
            detail: None,
        };
        self.record_probe_meta(id, meta, branding)
    }

    /// Persist one probe's metadata, applying only the row branding the
    /// verdict earned: a gated probe (master switch off, record or chain
    /// disabled) and a chain outage must never brand the record itself
    /// failed, so those leave `last_ok_ms` / `last_error` / `latency_ms`
    /// exactly as they were and only stamp `last_probe_ms` + state.
    fn record_probe_meta(
        &self,
        id: &str,
        meta: ProbeMeta,
        branding: ProbeBranding,
    ) -> Result<Option<Proxy>, String> {
        let _guard = self.lock_writes();
        self.ensure_writable()?;
        let mut file = self.snapshot();
        let Some(position) = file.proxies.iter().position(|p| p.id == id) else {
            return Ok(None);
        };
        {
            let proxy = &mut file.proxies[position];
            match branding {
                ProbeBranding::Success(latency_ms) | ProbeBranding::RecordOk(latency_ms) => {
                    proxy.last_ok_ms = Some(meta.last_probe_ms);
                    proxy.latency_ms = Some(latency_ms);
                    proxy.last_error = None;
                }
                ProbeBranding::Failure(error) => {
                    proxy.last_error = Some(error);
                    proxy.latency_ms = None;
                }
                ProbeBranding::Unbranded => {}
            }
        }
        file.probe_meta.insert(id.to_string(), meta);
        self.persist(&file)?;
        let updated = file.proxies[position].clone();
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = file;
        Ok(Some(updated))
    }

    /// Stamp, persist and return one probe outcome. A persist failure is
    /// logged, never hidden inside the verdict: the dial result stands.
    fn finish_probe(&self, mut outcome: ProbeOutcome, branding: ProbeBranding) -> ProbeOutcome {
        outcome.last_probe_ms = now_ms();
        let meta = ProbeMeta {
            last_probe_ms: outcome.last_probe_ms,
            state: outcome.state.clone(),
            target_url: outcome.target_url.clone(),
            target_host: outcome.target_host.clone(),
            exit_host: outcome.exit_host.clone(),
            exit_ip: outcome.exit_ip.clone(),
            chain_proxy_id: outcome.chain_proxy_id.clone(),
            detail: outcome.detail.clone(),
        };
        if let Err(error) = self.record_probe_meta(&outcome.id, meta, branding) {
            tracing::warn!(proxy = %outcome.id, %error, "probe outcome could not be persisted");
        }
        outcome
    }

    /// One dial through `plan`. The outer `Err` is a setup failure (client
    /// build, relay rewrite) that fails closed before anything is sent; the
    /// inner result is the dial verdict, with its latency either way.
    async fn dial_probe(
        &self,
        plan: &crate::upstream::egress::EgressPlan,
        probe_url: &str,
        connect_timeout_ms: u64,
        request_timeout_ms: u64,
    ) -> Result<(Result<u16, String>, u64), String> {
        let (connect_timeout_ms, request_timeout_ms) =
            probe_timeouts(connect_timeout_ms, request_timeout_ms);
        let client = self.client_for(plan, connect_timeout_ms, request_timeout_ms)?;
        // Fail closed: falling back to the raw probe URL would send the
        // relay token straight to the probe target, around the relay.
        // A relay plan addresses the relay endpoint verbatim; the probe
        // target rides in the x-relay-* envelope, as in real dispatch.
        let target = plan.relay_url_for(probe_url)?;
        let envelope = plan.headers_for(probe_url)?;
        let started = std::time::Instant::now();
        let result = async {
            let mut request = client.get(&target);
            for (name, value) in envelope {
                request = request.header(name, value);
            }
            let mut response = request
                .timeout(std::time::Duration::from_millis(request_timeout_ms))
                .send()
                .await
                .map_err(|e| format!("probe failed: {}", mask_proxy_url_error(&e)))?;
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            // Read a bounded prefix of the body: the verdict is about
            // the response *shape*, not just the status line. A relay
            // (or captive portal / intercepting proxy) error page can
            // answer 200 in place of the target, and branding that
            // `ok` distributes a broken exit as Alive.
            const PROBE_BODY_CAP: usize = 64 * 1024;
            let mut body: Vec<u8> = Vec::new();
            let mut truncated = false;
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if body.len() + chunk.len() > PROBE_BODY_CAP {
                            body.extend_from_slice(
                                &chunk[..PROBE_BODY_CAP - body.len().min(PROBE_BODY_CAP)],
                            );
                            truncated = true;
                            break;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        return Err(format!(
                            "probe failed reading the response body: {}",
                            mask_proxy_url_error(&e)
                        ));
                    }
                }
            }
            validate_probe_response(probe_url, status, content_type.as_deref(), &body, truncated)
        }
        .await;
        Ok((result, started.elapsed().as_millis() as u64))
    }

    /// Probe one stored proxy through the plan real traffic would use (global
    /// chain included) and persist the verdict.
    ///
    /// Scope honesty: a proxy that is not in service is never reported `ok`.
    /// Master switch off, a disabled record, and a disabled (or missing)
    /// chain hop each get their own `state`, are not dialled, and do not
    /// brand the row failed. When the chain hop is in the path and the
    /// combined dial fails, the record is re-probed on its own so a chain
    /// outage reads as `chain_failed`, never as this record's failure.
    pub async fn probe(
        &self,
        id: &str,
        probe_url: &str,
        connect_timeout_ms: u64,
        request_timeout_ms: u64,
    ) -> Result<ProbeOutcome, String> {
        self.probe_checked(id, probe_url, connect_timeout_ms, request_timeout_ms, |_, _| {
            true
        })
        .await
    }

    /// [`Self::probe`] with an execution-time permission re-gate:
    /// `check` judges the snapshot record and chain hop actually
    /// about to dial, immediately before each dial, so a concurrent
    /// edit/designation between the handler's gate and the probe
    /// cannot slip designated credentials past it.
    pub async fn probe_checked(
        &self,
        id: &str,
        probe_url: &str,
        connect_timeout_ms: u64,
        request_timeout_ms: u64,
        check: impl Fn(&Proxy, Option<&Proxy>) -> bool,
    ) -> Result<ProbeOutcome, String> {
        let file = self.snapshot();
        let proxy = file
            .get(id)
            .cloned()
            .ok_or_else(|| format!("proxy '{id}' not found"))?;
        let chain = file.upstream.clone();
        let chain_record = chain
            .proxy_id
            .as_deref()
            .and_then(|chain_id| file.get(chain_id).cloned());
        let is_chain_record = chain.proxy_id.as_deref() == Some(id);
        let (target_url, target_host) = probe_target_naming(probe_url);
        let (exit_host, exit_ip, exit_masked) = exit_naming(&proxy);
        let (chain_exit_host, chain_exit_ip) = match &chain_record {
            Some(record) => {
                let (host, ip, _) = exit_naming(record);
                (host, ip)
            }
            None => (None, None),
        };
        let mut outcome = ProbeOutcome {
            id: id.to_string(),
            ok: false,
            latency_ms: 0,
            status: None,
            error: None,
            state: String::new(),
            detail: None,
            scope: "not_probed".to_string(),
            proxies_enabled: file.proxies_enabled,
            record_enabled: proxy.enabled,
            chain_enabled: chain.enabled,
            chain_applied: false,
            chain_proxy_id: chain.proxy_id.as_deref().map(sanitize_credentialled_name),
            target_url,
            target_host,
            exit_host,
            exit_ip,
            exit_masked,
            chain_exit_host,
            chain_exit_ip,
            last_probe_ms: 0,
            probe_ok_ttl_ms: PROBE_OK_TTL_MS,
        };

        // Gates, in precedence order. None of these dial, none report ok,
        // and none brand the record failed.
        let gate: Option<(&str, String)> = if !file.proxies_enabled {
            Some((
                "proxies_disabled",
                "not probed: the master proxy switch is off, so this proxy is not in service"
                    .to_string(),
            ))
        } else if !proxy.enabled {
            Some((
                "record_disabled",
                "not probed: this proxy record is disabled".to_string(),
            ))
        } else if is_chain_record && !chain.enabled {
            Some((
                "chain_disabled",
                "not probed: this proxy is configured as the upstream chain, but the chain is disabled"
                    .to_string(),
            ))
        } else if chain.enabled && !is_chain_record {
            match (&chain.proxy_id, &chain_record) {
                (None, _) => Some((
                    "chain_unavailable",
                    "not probed: the upstream chain is enabled but names no proxy".to_string(),
                )),
                (Some(chain_id), None) => Some((
                    "chain_unavailable",
                    format!(
                        "not probed: the upstream chain names proxy '{}', which is no longer in the store",
                        sanitize_credentialled_name(chain_id)
                    ),
                )),
                (Some(chain_id), Some(record)) if !record.enabled => Some((
                    "chain_disabled",
                    format!(
                        "not probed: the upstream chain proxy '{}' is disabled",
                        sanitize_credentialled_name(chain_id)
                    ),
                )),
                _ => None,
            }
        } else {
            None
        };
        if let Some((state, detail)) = gate {
            outcome.state = state.to_string();
            outcome.detail = Some(detail);
            return Ok(self.finish_probe(outcome, ProbeBranding::Unbranded));
        }

        let chain_hop = if chain.enabled && !is_chain_record {
            chain_record.clone()
        } else {
            None
        };
        outcome.chain_applied = chain.enabled;
        outcome.scope = if chain_hop.is_some() {
            "record_via_chain".to_string()
        } else if is_chain_record && chain.enabled {
            "chain_record".to_string()
        } else {
            "record_only".to_string()
        };

        // A record that cannot even build its own hop is a caller-visible
        // error, as before; a chain hop that cannot build is the chain's
        // state, not this record's failure.
        crate::upstream::egress::Hop::from_record(&proxy)?;
        if let Some(record) = &chain_hop {
            if let Err(error) = crate::upstream::egress::Hop::from_record(record) {
                outcome.state = "chain_unavailable".to_string();
                outcome.detail = Some(format!(
                    "not probed: the upstream chain proxy '{}' is unusable: {error}",
                    sanitize_credentialled_name(&record.id)
                ));
                outcome.scope = "not_probed".to_string();
                outcome.chain_applied = false;
                return Ok(self.finish_probe(outcome, ProbeBranding::Unbranded));
            }
        }
        let plan = match crate::upstream::egress::EgressPlan::plan_for_record(self, &proxy) {
            Ok(plan) => plan,
            Err(error) if chain_hop.is_some() => {
                outcome.state = "chain_incompatible".to_string();
                outcome.detail = Some(format!(
                    "not probed: this record cannot compose with the upstream chain: {error}"
                ));
                outcome.scope = "not_probed".to_string();
                outcome.chain_applied = false;
                return Ok(self.finish_probe(outcome, ProbeBranding::Unbranded));
            }
            Err(error) => return Err(error),
        };

        if !check(&proxy, chain_hop.as_ref()) {
            return Err(PROBE_REFUSED.to_string());
        }
        let (result, latency_ms) = self
            .dial_probe(&plan, probe_url, connect_timeout_ms, request_timeout_ms)
            .await?;
        outcome.latency_ms = latency_ms;
        match result {
            Ok(status) => {
                outcome.ok = true;
                outcome.state = "ok".to_string();
                outcome.status = Some(status);
                Ok(self.finish_probe(outcome, ProbeBranding::Success(latency_ms)))
            }
            Err(error) if chain_hop.is_none() => {
                outcome.state = "failed".to_string();
                outcome.error = Some(error.clone());
                Ok(self.finish_probe(outcome, ProbeBranding::Failure(error)))
            }
            Err(combined_error) => {
                // Attribute before branding: re-probe the record without the
                // chain hop. Only a record that also fails on its own earns
                // `failed` / `last_error`.
                let alone_plan = crate::upstream::egress::EgressPlan {
                    source: crate::upstream::egress::EgressSource::Provider,
                    upstream: None,
                    layer: Some(crate::upstream::egress::Hop::from_record(&proxy)?),
                    notes: Vec::new(),
                };
                let chain_id = chain_hop
                    .as_ref()
                    .map(|record| sanitize_credentialled_name(&record.id))
                    .unwrap_or_default();
                if !check(&proxy, None) {
                    return Err(PROBE_REFUSED.to_string());
                }
                match self
                    .dial_probe(
                        &alone_plan,
                        probe_url,
                        connect_timeout_ms,
                        request_timeout_ms,
                    )
                    .await
                {
                    Ok((Ok(status), alone_latency_ms)) => {
                        outcome.state = "chain_failed".to_string();
                        outcome.status = Some(status);
                        outcome.latency_ms = alone_latency_ms;
                        outcome.detail = Some(format!(
                            "record reachable without the chain (HTTP {status}), but the path \
                             through upstream chain proxy '{chain_id}' failed: {combined_error}"
                        ));
                        Ok(self.finish_probe(outcome, ProbeBranding::RecordOk(alone_latency_ms)))
                    }
                    Ok((Err(alone_error), alone_latency_ms)) => {
                        outcome.state = "failed".to_string();
                        outcome.latency_ms = alone_latency_ms;
                        outcome.detail = Some(format!(
                            "record unreachable without the chain too; combined path error: {combined_error}"
                        ));
                        outcome.error = Some(alone_error.clone());
                        Ok(self.finish_probe(outcome, ProbeBranding::Failure(alone_error)))
                    }
                    Err(setup_error) => {
                        outcome.state = "path_failed".to_string();
                        outcome.detail = Some(format!(
                            "path through upstream chain proxy '{chain_id}' failed ({combined_error}) \
                             and the record-only attribution probe could not run: {setup_error}"
                        ));
                        Ok(self.finish_probe(outcome, ProbeBranding::Unbranded))
                    }
                }
            }
        }
    }

    /// Number of cached plan clients (observable for tests/status).
    pub fn client_count(&self) -> usize {
        self.clients.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// The `Client` for a plan, built once and reused. Account pins key
    /// into this cache too, so it is capped: a full cache is cleared
    /// rather than grown without bound by churning pin URLs (the next
    /// dispatch rebuilds the one client it needs).
    pub fn client_for(
        &self,
        plan: &crate::upstream::egress::EgressPlan,
        connect_timeout_ms: u64,
        request_timeout_ms: u64,
    ) -> Result<reqwest::Client, String> {
        const MAX_CLIENTS: usize = 256;
        // Timeouts are baked into the client, so they are part of its
        // identity: a probe's short-capped client must not be handed to a
        // chat dispatch (or a 600s dispatch client to a probe).
        let key = format!(
            "{}|{connect_timeout_ms}|{request_timeout_ms}",
            plan.client_cache_key()
        );
        if let Some(client) = self
            .clients
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return Ok(client.clone());
        }
        let client = plan.build_client(connect_timeout_ms, request_timeout_ms)?;
        let mut clients = self.clients.write().unwrap_or_else(|e| e.into_inner());
        if clients.len() >= MAX_CLIENTS && !clients.contains_key(&key) {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }
}

/// What a probe verdict may write onto the stored row. Gated probes and
/// chain outages are `Unbranded`: they stamp probe metadata only.
enum ProbeBranding {
    Success(u64),
    /// The record proved reachable on its own while the chain path failed:
    /// `last_ok_ms` advances, but the persisted state stays `chain_failed`.
    RecordOk(u64),
    Failure(String),
    Unbranded,
}

/// Name a record's exit for a probe result: `(host, ip, masked)`. `ip` is
/// only set when the host is an IP literal — a hostname exit is named as a
/// host, never resolved locally and dressed up as the exit IP (socks5h and
/// relays resolve elsewhere, so a local answer could name the wrong exit).
fn exit_naming(record: &Proxy) -> (Option<String>, Option<String>, Option<String>) {
    let dial = record.dial_url().unwrap_or_else(|_| record.url.clone());
    let masked = Some(mask_proxy_url(&dial));
    let host = reqwest::Url::parse(&dial)
        .ok()
        .and_then(|url| {
            url.host_str()
                .map(|host| host.trim_matches(['[', ']']).to_string())
        })
        .filter(|host| !host.is_empty());
    let ip = host
        .as_deref()
        .and_then(|host| host.parse::<std::net::IpAddr>().ok())
        .map(|ip| ip.to_string());
    (host, ip, masked)
}

/// Name a probe target: `(url, host)` with userinfo, query and fragment
/// stripped, so a probe URL carrying a token is never echoed or persisted.
fn probe_target_naming(probe_url: &str) -> (Option<String>, Option<String>) {
    let Ok(parsed) = reqwest::Url::parse(probe_url.trim()) else {
        return (None, None);
    };
    let Some(host) = parsed.host_str().filter(|host| !host.is_empty()) else {
        return (None, None);
    };
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let path = if parsed.path().is_empty() {
        "/"
    } else {
        parsed.path()
    };
    (
        Some(format!("{}://{authority}{path}", parsed.scheme())),
        Some(host.trim_matches(['[', ']']).to_string()),
    )
}

/// Result of one probe, as `POST /v1/proxies/{id}/test` returns it.
///
/// `id` / `ok` / `latency_ms` / `status` / `error` are the original contract;
/// everything else is additive. `ok` is true only when `state` is `ok`: a
/// proxy that is not in service (`proxies_disabled`, `record_disabled`,
/// `chain_disabled`, `chain_unavailable`, `chain_incompatible`) or whose
/// chain path failed (`chain_failed`, `path_failed`) is never `ok`, and
/// `error` is set only for `failed` — the record's own failure. The result
/// names its scope (`scope`, the enabled/applied flags, `chain_proxy_id`),
/// its target (`target_url`, `target_host`) and its exit (`exit_host`,
/// `exit_ip` when the exit host is an IP literal, `exit_masked`, plus the
/// chain hop's `chain_exit_host` / `chain_exit_ip`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeOutcome {
    pub id: String,
    pub ok: bool,
    pub latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `ok`, `failed`, `proxies_disabled`, `record_disabled`,
    /// `chain_disabled`, `chain_unavailable`, `chain_incompatible`,
    /// `chain_failed` or `path_failed`.
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// `record_only`, `record_via_chain`, `chain_record` or `not_probed`.
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub proxies_enabled: bool,
    #[serde(default)]
    pub record_enabled: bool,
    #[serde(default)]
    pub chain_enabled: bool,
    #[serde(default)]
    pub chain_applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_proxy_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_masked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_exit_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain_exit_ip: Option<String>,
    /// Epoch ms this probe finished; persisted as the row's
    /// `last_probe_ms`, so a success older than `probe_ok_ttl_ms` expires
    /// to `stale` in the masked row view.
    #[serde(default)]
    pub last_probe_ms: u64,
    #[serde(default)]
    pub probe_ok_ttl_ms: u64,
}

fn apply_string(body: &serde_json::Value, key: &str, target: &mut String) {
    if let Some(value) = body.get(key).and_then(|v| v.as_str()) {
        *target = value.to_string();
    }
}

fn apply_opt_string(body: &serde_json::Value, key: &str, target: &mut Option<String>) {
    match body.get(key) {
        None => {}
        Some(serde_json::Value::Null) => *target = None,
        Some(value) => *target = value.as_str().map(|text| text.to_string()),
    }
}

/// Redact any userinfo a transport error picked up from the URL it was
/// dialling. reqwest's `Display` embeds the URL, and the proxy URL carries the
/// password, so the raw message must never be persisted in `last_error`.
fn mask_proxy_url_error(error: &reqwest::Error) -> String {
    let raw = error.to_string();
    let mut masked = raw.clone();
    for token in raw.split_whitespace() {
        if !token.contains("://") || !token.contains('@') {
            continue;
        }
        let candidate = token.trim_end_matches([';', ',', ')']);
        if let Ok(url) = reqwest::Url::parse(candidate) {
            if !url.username().is_empty() {
                masked = masked.replace(token, &mask_proxy_url(candidate));
            }
        }
    }
    if error.is_timeout() {
        format!("{masked} (timeout)")
    } else {
        masked
    }
}

fn now_ms() -> u64 {
    crate::time::now_ms()
}

// ── HTTP surface ──────────────────────────────────────────────────────────────

/// Routes this module owns. Merged with
/// `.merge(crate::server::proxies_admin::router())` in the server builder, and
/// every handler is behind [`crate::server::auth::require_management`] exactly
/// like `/v1/providers`.
pub fn router() -> axum::Router<Arc<crate::server::AppState>> {
    use axum::routing::{get, patch, post};
    axum::Router::new()
        .route("/v1/proxies", get(proxies_list).post(proxies_create))
        .route("/v1/proxies/distribute", post(proxies_distribute))
        .route("/v1/proxies/enabled", axum::routing::put(proxies_enabled_put))
        .route(
            "/v1/proxies/upstream",
            get(upstream_get).put(upstream_put),
        )
        .route(
            "/v1/proxies/{id}",
            patch(proxies_patch).delete(proxies_delete),
        )
        .route("/v1/proxies/{id}/test", post(proxies_test))
        .route(
            "/v1/providers/{provider}/proxy",
            get(provider_proxy_get).put(provider_proxy_put),
        )
        .route(
            "/v1/proxies/account/{connection_id}",
            get(account_proxy_get).put(account_proxy_put),
        )
}

/// The upstream-chain view: what is stored, what it resolves to (masked), and
/// the limits of a one-hop chain stated in the body rather than implied.
fn upstream_json(store: &ProxyStore) -> serde_json::Value {
    let chain = store.upstream();
    let proxy = chain
        .proxy_id
        .as_deref()
        .and_then(|id| store.get(id))
        .map(|record| store.masked_record(&record));
    serde_json::json!({
        "enabled": chain.enabled,
        "proxy_id": chain.proxy_id,
        "proxy": proxy,
        "limits": UPSTREAM_CHAIN_LIMITS,
    })
}

/// How many enabled accounts carry their exit on the connection itself
/// (`proxy_url`, e.g. from a distribute) rather than in the store's
/// assignment maps, split by hop kind. The chain-clash check can see
/// provider/account assignments in this response, but distributed
/// accounts were invisible to it: enabling a tunnel chain over
/// tunnel `proxy_url`s (or a relay chain over relay ones) then failed
/// every such account closed at compose time with no warning. Counts
/// cover enabled connections only — a disabled account does not dial,
/// so it cannot clash — and an unclassifiable non-empty `proxy_url`
/// counts as `invalid` (it already fails closed on its own).
fn account_proxy_url_counts<'a>(
    connections: impl IntoIterator<Item = (bool, Option<&'a str>)>,
) -> serde_json::Value {
    use crate::upstream::egress::ProxyKind as UrlKind;
    let (mut tunnel, mut relay, mut invalid) = (0usize, 0usize, 0usize);
    for (enabled, proxy_url) in connections {
        if !enabled {
            continue;
        }
        let Some(url) = proxy_url.map(str::trim).filter(|url| !url.is_empty()) else {
            continue;
        };
        match crate::upstream::egress::classify_kind(url) {
            Some(UrlKind::Http | UrlKind::Socks5) => tunnel += 1,
            Some(UrlKind::CfWorker) => relay += 1,
            None => invalid += 1,
        }
    }
    serde_json::json!({
        "tunnel": tunnel,
        "relay": relay,
        "invalid": invalid,
        "total": tunnel + relay + invalid,
    })
}

fn require_management_or_reply(
    state: &Arc<crate::server::AppState>,
    headers: &axum::http::HeaderMap,
) -> Option<Response> {
    match crate::server::auth::require_management(state, headers) {
        Ok(()) => None,
        Err(error) => Some(error.into()),
    }
}

fn bad_request(message: impl Into<String>) -> Response {
    crate::errors::ApiError::new(400, message).into()
}

fn not_found(message: impl Into<String>) -> Response {
    crate::errors::ApiError::new(404, message).into()
}

/// `GET /v1/proxies` — the registry (masked), plus the assignment map so the
/// dashboard renders the precedence in one round trip.
pub async fn proxies_list(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let store = &state.proxies;
    // Distributed accounts carry their exit on the connection, outside
    // the assignment maps; surface their tunnel/relay counts so the
    // chain-clash warning can see them (see `account_proxy_url_counts`).
    // Borrowed under the read lock, never cloned whole.
    let account_proxy_url_counts = state.provider_connections.with_connections(|connections| {
        account_proxy_url_counts(
            connections
                .iter()
                .map(|conn| (conn.enabled, conn.proxy_url.as_deref())),
        )
    });
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "proxies": store.list_masked(),
            "load_error": store.load_error(),
            "provider_assignments": store.provider_assignments(),
            "account_assignments": store.account_assignments(),
            "account_proxy_url_counts": account_proxy_url_counts,
            "upstream": upstream_json(store),
            "proxies_enabled": store.proxies_enabled(),
        })),
    )
        .into_response()
}

/// Whether this pool record dials an internal endpoint (tunnel or
/// relay origin). Judged on the dial URL, credentials included.
fn proxy_dial_is_internal(proxy: &Proxy) -> bool {
    let dial = proxy.dial_url().unwrap_or_else(|_| proxy.url.clone());
    crate::server::providers_admin::url_host_is_internal(&dial)
}

pub async fn proxies_enabled_put(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let parsed: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return bad_request(format!("invalid JSON body: {e}")),
    };
    let Some(enabled) = parsed.get("enabled").and_then(|v| v.as_bool()) else {
        return bad_request("enabled must be a boolean".to_string());
    };
    if enabled != state.proxies.proxies_enabled() {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
        // The master switch arms/disarms every enabled pool record,
        // including an internal one serving only public connections
        // (no internal connection for the reroute gate to see).
        if state
            .proxies
            .snapshot()
            .proxies
            .iter()
            .any(|proxy| proxy.enabled && proxy_dial_is_internal(proxy))
            || state
                .settings()
                .effective_egress_proxy_url()
                .is_some_and(crate::server::providers_admin::url_host_is_internal)
            || crate::server::admin::free_lane_dial_is_internal(&state, "opencode")
        {
            if let Err(e) = crate::server::auth::require_not_admin_key(
                &state,
                &headers,
                "toggling the proxy master switch with an internal pool proxy enabled",
            ) {
                return e.into();
            }
        }
    }
    match state.proxies.set_proxies_enabled(enabled) {
        Ok(enabled) => {
            state.audit("proxy.enabled", format!("enabled={enabled}"), true);
            (axum::http::StatusCode::OK, Json(serde_json::json!({"proxies_enabled": enabled}))).into_response()
        }
        Err(e) => {
            state.audit("proxy.enabled", format!("enabled={enabled} failed"), false);
            bad_request(e)
        }
    }
}

/// `POST /v1/proxies` — create. The response is the masked view; the password
/// and relay token go in and never come back out.
pub async fn proxies_create(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let proxy: Proxy = match serde_json::from_slice(&body) {
        Ok(proxy) => proxy,
        Err(error) => return bad_request(format!("invalid proxy: {error}")),
    };
    // Judge the normalized candidate: creating (or upsert-retargeting)
    // a pool proxy at an internal host is operator-tier, like arming
    // an internal provider endpoint. An unchanged internal record
    // re-posted by an admin key still passes.
    let mut candidate = proxy.clone();
    if let Err(error) = candidate.normalize() {
        state.audit("proxy.upsert", "failed", false);
        return bad_request(error);
    }
    let before = state.proxies.get(&candidate.id);
    let changed = before
        .as_ref()
        .is_none_or(|b| proxy_dial_identity(b) != proxy_dial_identity(&candidate));
    if let Err(e) = crate::server::admin::internal_dial_gate(
        &state,
        &headers,
        changed,
        Some(&candidate.url),
        "creating or retargeting an internal pool proxy",
    ) {
        state.audit("proxy.upsert", "internal pool proxy refused for admin key", false);
        return e.into();
    }
    // Retargeting away from an internal record is delete-equivalent
    // sabotage even when unassigned and enabled state is unchanged.
    if changed && before.as_ref().is_some_and(proxy_dial_is_internal) {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "retargeting an internal pool proxy",
        ) {
            return e.into();
        }
    }
    let enabled_changed = before
        .as_ref()
        .is_some_and(|b| b.enabled != candidate.enabled);
    let enabling = candidate.enabled && before.as_ref().is_none_or(|b| !b.enabled);
    let candidate_dial = candidate.dial_url().unwrap_or_else(|_| candidate.url.clone());
    let disabling = !candidate.enabled && before.as_ref().is_some_and(|b| b.enabled);
    let enabling_internal_dial = (enabling || disabling)
        && (crate::server::providers_admin::url_host_is_internal(&candidate_dial)
            || before.as_ref().is_some_and(proxy_dial_is_internal));
    if enabling_internal_dial {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "enabling or disabling an internal pool proxy",
        ) {
            return e.into();
        }
    }
    if (changed || enabled_changed) && proxy_affects_internal(&state, &candidate.id) {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    if (changed || enabled_changed) && proxy_affects_designated(&state, &candidate.id) {
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    match state.proxies.upsert(proxy) {
        Ok(proxy) => {
            state.audit("proxy.upsert", format!("id={}", proxy.id), true);
            (
                axum::http::StatusCode::CREATED,
                Json(state.proxies.masked_record(&proxy)),
            )
                .into_response()
        }
        Err(error) => {
            state.audit("proxy.upsert", "failed", false);
            bad_request(error)
        }
    }
}

/// One planned distribute assignment: account + stored proxy + the real
/// dial URL (server-side only; responses carry the masked form).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributeAssignment {
    pub connection_id: String,
    pub provider: String,
    pub proxy_id: String,
    pub dial_url: String,
}

/// Plan a distribute: pair each connection with a proxy round-robin
/// (`rotate`) or all with the first. Pure, so the pairing is testable
/// without a store; the handler validates existence before calling it.
pub fn plan_distribute(
    connections: &[(String, String)],
    proxies: &[(String, String)],
    rotate: bool,
) -> Vec<DistributeAssignment> {
    if connections.is_empty() || proxies.is_empty() {
        return Vec::new();
    }
    connections
        .iter()
        .enumerate()
        .map(|(index, (connection_id, provider))| {
            let (proxy_id, dial_url) = if rotate {
                &proxies[index % proxies.len()]
            } else {
                &proxies[0]
            };
            DistributeAssignment {
                connection_id: connection_id.clone(),
                provider: provider.clone(),
                proxy_id: proxy_id.clone(),
                dial_url: dial_url.clone(),
            }
        })
        .collect()
}

/// Whether a stored exit is fit to hand out in a distribute, from its last
/// probe verdict. `Alive` is a success inside [`PROBE_OK_TTL_MS`]; `Dead` is
/// a last verdict of failure; `Stale` (success older than the TTL) and
/// `Untested` (never branded either way) are not known dead, just unproven.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyLiveness {
    Alive,
    Stale,
    Untested,
    Dead,
}

impl Proxy {
    fn liveness_at(&self, meta: Option<&ProbeMeta>, now_ms: u64) -> ProxyLiveness {
        if let Some(meta) = meta {
            match meta.state.as_str() {
                "failed" => return ProxyLiveness::Dead,
                "ok" => {
                    return if now_ms.saturating_sub(meta.last_probe_ms) <= PROBE_OK_TTL_MS {
                        ProxyLiveness::Alive
                    } else {
                        ProxyLiveness::Stale
                    };
                }
                // Gated and chain verdicts never branded the record itself
                // (see `ProbeBranding`), so they say nothing about this
                // exit; fall through to the row's own evidence. A
                // `chain_failed` record that proved reachable alone has a
                // fresh `last_ok_ms` and reads Alive, as it should: the
                // distribute assigns its tunnel URL directly.
                _ => {}
            }
        }
        // Success clears `last_error` and failure sets it, so a stored error
        // means the last branded verdict was a failure — including legacy
        // rows with no probe metadata and records gated since failing.
        if self.last_error.is_some() {
            return ProxyLiveness::Dead;
        }
        match self.last_ok_ms {
            Some(at) if now_ms.saturating_sub(at) <= PROBE_OK_TTL_MS => ProxyLiveness::Alive,
            Some(_) => ProxyLiveness::Stale,
            None => ProxyLiveness::Untested,
        }
    }
}

/// Distribute candidates left out, by reason, so the result can say what was
/// skipped instead of silently handing out fewer (or deader) exits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DistributeSkipped {
    pub dead: usize,
    pub stale: usize,
    pub untested: usize,
    pub invalid: usize,
}

impl DistributeSkipped {
    pub fn total(&self) -> usize {
        self.dead + self.stale + self.untested + self.invalid
    }

    /// `"2 dead, 1 stale"` — only the reasons that actually occurred.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.dead > 0 {
            parts.push(format!("{} dead", self.dead));
        }
        if self.stale > 0 {
            parts.push(format!("{} stale", self.stale));
        }
        if self.untested > 0 {
            parts.push(format!("{} untested", self.untested));
        }
        if self.invalid > 0 {
            parts.push(format!("{} invalid URL", self.invalid));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(", ")
        }
    }
}

/// The exits a distribute may use, plus what was skipped and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistributeSelection {
    pub proxies: Vec<(String, String)>,
    pub skipped: DistributeSkipped,
    /// True when no recently-ok exit existed and stale/untested exits were
    /// used instead. The result names this rather than implying the exits
    /// were proven alive.
    pub fallback: bool,
}

/// Pick the exits a distribute may hand out. Known-dead exits (last verdict
/// failed) are never distributed. Recently-ok exits win outright: when any
/// exist, stale and untested exits are skipped too. Only when nothing is
/// recently ok do stale/untested (not known dead) exits get used, so a
/// freshly imported, never-tested pool still distributes — and when every
/// candidate is dead the selection is empty and the handler errors with the
/// skipped counts instead of silently assigning a dead exit.
pub fn select_distribute_proxies(
    candidates: Vec<(String, String, ProxyLiveness)>,
) -> DistributeSelection {
    let any_alive = candidates
        .iter()
        .any(|(_, _, liveness)| *liveness == ProxyLiveness::Alive);
    let mut selection = DistributeSelection {
        proxies: Vec::new(),
        skipped: DistributeSkipped::default(),
        fallback: !any_alive,
    };
    for (id, url, liveness) in candidates {
        let use_it = match liveness {
            ProxyLiveness::Alive => true,
            ProxyLiveness::Stale | ProxyLiveness::Untested => !any_alive,
            ProxyLiveness::Dead => false,
        };
        if use_it {
            selection.proxies.push((id, url));
        } else {
            match liveness {
                ProxyLiveness::Dead => selection.skipped.dead += 1,
                ProxyLiveness::Stale => selection.skipped.stale += 1,
                ProxyLiveness::Untested => selection.skipped.untested += 1,
                ProxyLiveness::Alive => unreachable!("alive exits are always used"),
            }
        }
    }
    selection
}

fn id_list(body: &serde_json::Value, keys: &[&str]) -> Result<Option<Vec<String>>, String> {
    for key in keys {
        match body.get(*key) {
            None | Some(serde_json::Value::Null) => continue,
            Some(serde_json::Value::Array(items)) => {
                let mut ids = Vec::with_capacity(items.len());
                for item in items {
                    let id = item
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        .ok_or_else(|| format!("{key} must be an array of non-empty id strings"))?;
                    if !ids.iter().any(|seen: &String| seen == id) {
                        ids.push(id.to_string());
                    }
                }
                return Ok(Some(ids));
            }
            Some(_) => return Err(format!("{key} must be an array of id strings")),
        }
    }
    Ok(None)
}

/// Assigning an internal-dial pool proxy is operator-tier, same as
/// creating one: an admin key must not route traffic through an
/// internal exit the operator merely stored.
#[allow(clippy::result_large_err)]
/// Whether editing/deleting this pool proxy reroutes an internal
/// connection (account pin, provider assignment, or global chain).
fn proxy_affects_internal(state: &Arc<crate::server::AppState>, proxy_id: &str) -> bool {
    let conns = state.provider_connections.all_unmasked();
    let internal = |conn: &crate::server::providers_admin::ProviderConnection| {
        crate::server::admin::connection_dial_is_internal(state, conn)
    };
    let chain = state.proxies.upstream();
    if chain.enabled
        && chain.proxy_id.as_deref() == Some(proxy_id)
        && conns.iter().any(&internal)
    {
        return true;
    }
    if state
        .proxies
        .provider_assignments()
        .iter()
        .any(|(provider, id)| {
            id == proxy_id
                && conns
                    .iter()
                    .any(|conn| conn.provider == *provider && internal(conn))
        })
    {
        return true;
    }
    state
        .proxies
        .account_assignments()
        .iter()
        .any(|(conn_id, id)| {
            id == proxy_id
                && conns
                    .iter()
                    .any(|conn| conn.id == *conn_id && internal(conn))
        })
}

/// Whether editing/deleting this pool proxy reroutes a designated
/// free-lane account (account pin, provider assignment, or global
/// chain) — same identity move as PATCHing its `proxyUrl`.
fn proxy_affects_designated(state: &Arc<crate::server::AppState>, proxy_id: &str) -> bool {
    let conns = state.provider_connections.all_unmasked();
    let designated =
        |conn: &crate::server::providers_admin::ProviderConnection| conn.free_lane_account;
    let chain = state.proxies.upstream();
    if chain.enabled && chain.proxy_id.as_deref() == Some(proxy_id) && conns.iter().any(designated)
    {
        return true;
    }
    if state
        .proxies
        .provider_assignments()
        .iter()
        .any(|(provider, id)| {
            id == proxy_id
                && conns
                    .iter()
                    .any(|conn| conn.provider == *provider && designated(conn))
        })
    {
        return true;
    }
    state
        .proxies
        .account_assignments()
        .iter()
        .any(|(conn_id, id)| {
            id == proxy_id
                && conns
                    .iter()
                    .any(|conn| conn.id == *conn_id && designated(conn))
        })
}

/// Canonical identity of one proxy dial for equality judgement:
/// host, effective port, and decoded credentials. Scheme and path
/// are not identity: a dual-protocol exit accepts http/https/socks
/// spellings of the same endpoint+credentials, and a tunnel path
/// is ignored on the wire, so including either is a bypass. Two
/// spellings of the same exit (`http://user:pass@host:3128` vs
/// the `Url::to_string` form with its trailing slash, host case,
/// a default port spelled out, percent-encoded credentials,
/// structured vs embedded credentials, `socks5` vs `socks5h`)
/// must judge identical, or an unassigned twin record dials the
/// designated account's stored credentials to a caller-chosen URL.
fn normalized_proxy_identity(
    raw: &str,
) -> Option<(String, Option<u16>, String, Option<String>)> {
    // A zone id (`[fe80::1%25eth0]`) makes the URL unparsable;
    // strip it and retry so the dial still judges by identity
    // instead of falling back to exact-string comparison.
    let parsed = reqwest::Url::parse(raw.trim())
        .ok()
        .or_else(|| reqwest::Url::parse(&strip_host_zone(raw.trim())).ok())?;
    let host = canonical_proxy_host(parsed.host_str()?);
    let port = parsed.port().or(match parsed.scheme() {
        "http" => Some(80),
        "https" => Some(443),
        "socks5" | "socks5h" => Some(1080),
        _ => None,
    });
    Some((
        host,
        port,
        crate::percent_decode(parsed.username(), false),
        parsed
            .password()
            .map(|v| crate::percent_decode(v, false))
            .filter(|password| !password.is_empty()),
    ))
}

fn strip_host_zone(raw: &str) -> String {
    let Some(open) = raw.find('[') else {
        return raw.to_string();
    };
    let Some(close) = raw[open..].find(']').map(|offset| open + offset) else {
        return raw.to_string();
    };
    match raw[open..close].find('%') {
        Some(zone) => format!("{}{}", &raw[..open + zone], &raw[close..]),
        None => raw.to_string(),
    }
}

/// Host canonicalization the `url` crate only applies to special
/// schemes: socks hosts stay opaque there, so reparse through an
/// http URL to get IDNA/punycode and IPv4-form normalization for
/// every scheme.
fn canonical_proxy_host(host: &str) -> String {
    let decoded = crate::percent_decode(host.trim(), false);
    let decoded = decoded.trim_end_matches('.').to_string();
    let unbracketed = decoded
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(&decoded);
    // Zone id names the local interface, not the endpoint: the same
    // host through another interface is the same credential spend.
    let unzoned = unbracketed.split('%').next().unwrap_or(unbracketed);
    if let Ok(ip) = unzoned.parse::<std::net::IpAddr>() {
        return canonical_ip_host(ip);
    }
    let reparsed = reqwest::Url::parse(&format!("http://{decoded}/"))
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_string));
    match reparsed {
        // The reparse normalizes IPv4 spellings (hex/octal/integer
        // forms) the direct parse rejects; judge the result as an
        // address too so it meets the bracketed-IPv6 spelling.
        Some(host) => match host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<std::net::IpAddr>()
        {
            Ok(ip) => canonical_ip_host(ip),
            Err(_) => host.trim_end_matches('.').to_string(),
        },
        None => decoded.to_ascii_lowercase(),
    }
}

/// One address, one spelling: an IPv6 form that embeds the IPv4
/// endpoint it dials (mapped `::ffff:a.b.c.d`, compatible
/// `::a.b.c.d`, translated `::ffff:0:a.b.c.d`, NAT64
/// `64:ff9b::a.b.c.d`) is the same exit as the bare IPv4 twin, so
/// identity folds to the embedded address. Other IPv6 forms keep
/// their canonical compressed display.
fn canonical_ip_host(ip: std::net::IpAddr) -> String {
    let std::net::IpAddr::V6(v6) = ip else {
        return ip.to_string();
    };
    if let Some(v4) = v6.to_ipv4_mapped() {
        return v4.to_string();
    }
    let segs = v6.segments();
    let embedded = |hi: u16, lo: u16| {
        std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8).to_string()
    };
    if segs[..6] == [0, 0, 0, 0, 0, 0] && !(segs[6] == 0 && segs[7] <= 1) {
        return embedded(segs[6], segs[7]);
    }
    if segs[..4] == [0, 0, 0, 0] && segs[4] == 0xffff && segs[5] == 0 {
        return embedded(segs[6], segs[7]);
    }
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        return embedded(segs[6], segs[7]);
    }
    // NAT64 local-use 64:ff9b:1::/48: RFC 6052 /48 embedding
    // splits the IPv4 around the reserved u octet (bits 64-71).
    if segs[..3] == [0x0064, 0xff9b, 0x0001] {
        return std::net::Ipv4Addr::new(
            (segs[3] >> 8) as u8,
            segs[3] as u8,
            segs[4] as u8,
            (segs[5] >> 8) as u8,
        )
        .to_string();
    }
    v6.to_string()
}

fn same_proxy_identity(a: &str, b: &str) -> bool {
    match (normalized_proxy_identity(a), normalized_proxy_identity(b)) {
        (Some(left), Some(right)) => left == right,
        _ => a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/'),
    }
}

/// Every egress identity whose stored credentials an admin key
/// must not spend: designated rows' direct pins and the dial of
/// every record serving a designated row (account pin, provider
/// assignment, global chain), plus the operator's settings egress
/// fallback and configured free-lane pool exits — those last two
/// unconditionally, since their credentials are the operator's
/// whether or not a designated row currently exists.
fn protected_proxy_identities(state: &Arc<crate::state::AppState>) -> Vec<String> {
    let conns = state.provider_connections.all_unmasked();
    let designated: Vec<_> = conns.iter().filter(|conn| conn.free_lane_account).collect();
    let mut identities: Vec<String> = designated
        .iter()
        .filter_map(|conn| conn.proxy_url.clone())
        .collect();
    if !designated.is_empty() {
        let mut serving_ids: Vec<String> = Vec::new();
        for (conn_id, proxy_id) in state.proxies.account_assignments() {
            if designated.iter().any(|conn| conn.id == conn_id) {
                serving_ids.push(proxy_id);
            }
        }
        for (provider, proxy_id) in state.proxies.provider_assignments() {
            if designated.iter().any(|conn| conn.provider == provider) {
                serving_ids.push(proxy_id);
            }
        }
        if let Some(chain_id) = state.proxies.upstream().proxy_id {
            serving_ids.push(chain_id);
        }
        for proxy_id in serving_ids {
            if let Some(record) = state.proxies.get(&proxy_id) {
                identities.push(record.dial_url().unwrap_or_else(|_| record.url.clone()));
            }
        }
    }
    if let Some(egress) = state.settings().effective_egress_proxy_url() {
        identities.push(egress.to_string());
    }
    identities.extend(state.config.opencode_free_proxy_pool.iter().cloned());
    identities.retain(|identity| !identity.trim().is_empty());
    identities
}

/// Whether this dial spends a protected egress identity. An
/// unparsable protected identity fails closed: it cannot be
/// proven distinct from the dial, and a legacy/imported pin may
/// still dial through another parser.
fn proxy_dial_is_protected(state: &Arc<crate::state::AppState>, dial: &str) -> bool {
    protected_proxy_identities(state).iter().any(|identity| {
        normalized_proxy_identity(identity).is_none() || same_proxy_identity(identity, dial)
    })
}

/// Whether testing this proxy dials an egress identity serving a
/// designated free-lane account: the record itself (account pin,
/// provider assignment, global chain), a designated row's direct
/// `proxy_url` pin, the settings egress fallback, or a configured
/// free-lane pool exit spelling the
/// same normalized dial as this record — or the chain hop the
/// probe composes underneath it, judged the same way. Testing
/// dials stored proxy credentials to a caller-chosen URL and
/// installs liveness state, so it is operator-tier exactly like
/// editing the record.
fn proxy_test_affects_designated(
    state: &Arc<crate::state::AppState>,
    proxy_id: &str,
    dial: &str,
    chain_dial: Option<&str>,
) -> bool {
    if proxy_affects_designated(state, proxy_id) {
        return true;
    }
    if proxy_dial_is_protected(state, dial) {
        return true;
    }
    let chain = state.proxies.upstream();
    if chain.enabled
        && chain
            .proxy_id
            .as_deref()
            .is_some_and(|chain_id| chain_id != proxy_id && proxy_affects_designated(state, chain_id))
    {
        return true;
    }
    chain_dial.is_some_and(|chain_dial| proxy_dial_is_protected(state, chain_dial))
}

/// Copying a protected egress identity onto another connection,
/// provider, or the global chain spends the designated/operator
/// credentials just like testing it, so a changed assignment of
/// such a record is operator-tier. An unchanged assignment stays
/// allowed: the operator already placed it.
#[allow(clippy::result_large_err)]
fn protected_assignment_gate(
    state: &Arc<crate::server::AppState>,
    headers: &axum::http::HeaderMap,
    proxy_id: Option<&str>,
    current: Option<&str>,
) -> Result<(), crate::errors::ApiError> {
    let Some(id) = proxy_id else { return Ok(()) };
    if current == Some(id) {
        return Ok(());
    }
    let protected = proxy_affects_designated(state, id)
        || state
            .proxies
            .get(id)
            .is_some_and(|record| {
                proxy_dial_is_protected(
                    state,
                    &record.dial_url().unwrap_or_else(|_| record.url.clone()),
                )
            });
    if protected {
        crate::server::auth::require_not_admin_key(
            state,
            headers,
            "assigning a pool proxy serving a free-lane account",
        )?;
    }
    Ok(())
}

#[allow(clippy::result_large_err)]
fn pool_assignment_gate(
    state: &Arc<crate::server::AppState>,
    headers: &axum::http::HeaderMap,
    proxy_id: Option<&str>,
    current: Option<&str>,
) -> Result<(), crate::errors::ApiError> {
    let Some(id) = proxy_id else { return Ok(()) };
    if current == Some(id) {
        return Ok(());
    }
    if let Some(proxy) = state.proxies.get(id) {
        let dial = proxy.dial_url().unwrap_or_else(|_| proxy.url.clone());
        crate::server::admin::internal_dial_gate(
            state, headers, true, Some(&dial),
            "assigning an internal pool proxy",
        )?;
    }
    Ok(())
}

/// `POST /v1/proxies/distribute` — assign stored proxies to accounts by id,
/// server-side.
///
/// Body: `{connection_ids: [...], proxy_ids?: [...], rotate?: bool}` or
/// `{provider: "...", ...}` to target every connection of one provider.
/// Omitting `proxy_ids` uses the enabled tunnel pool (cf_relay entries are
/// not per-account exits and are excluded). Either way only alive exits are
/// distributed — see [`select_distribute_proxies`]: known-dead exits are
/// always skipped, recently-ok exits beat stale/untested ones, and when
/// nothing usable remains the request errors naming the skipped counts
/// instead of assigning a dead exit. The response carries the same counts
/// under `skipped`. The real dial URL is resolved
/// from the registry here and written to each account's `proxy_url`; it
/// never crosses the wire in either direction — a client only ever holds
/// the masked display form, and PATCHing that back would destroy the
/// stored credentials. Validation is all-or-nothing: every connection and
/// proxy must exist (and be enabled) before any account is written, and a
/// persist failure rolls the already-written accounts back.
pub async fn proxies_distribute(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let body: serde_json::Value = match crate::parse_json_object_body(&body) {
        Ok(body) => body,
        Err(error) => return bad_request(error),
    };
    let rotate = match body.get("rotate") {
        None | Some(serde_json::Value::Null) => true,
        Some(value) => match value.as_bool() {
            Some(rotate) => rotate,
            None => return bad_request("rotate must be a boolean"),
        },
    };
    // Resolve target connections: explicit ids, or every connection of a
    // named provider. Both spellings together must agree on the set.
    let all_connections = state.provider_connections.all_unmasked();
    let connection_ids = match id_list(&body, &["connection_ids", "connectionIds"]) {
        Ok(ids) => ids,
        Err(error) => return bad_request(error),
    };
    let provider = body
        .get("provider")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
        .map(str::to_string);
    let mut connections: Vec<crate::server::providers_admin::ProviderConnection> = Vec::new();
    if let Some(ids) = &connection_ids {
        if ids.is_empty() {
            return bad_request("connection_ids must name at least one connection");
        }
        for id in ids {
            match all_connections.iter().find(|conn| &conn.id == id) {
                Some(conn) => connections.push(conn.clone()),
                None => return not_found(format!("connection '{id}' not found")),
            }
        }
    }
    if let Some(provider) = &provider {
        let of_provider: Vec<_> = all_connections
            .iter()
            .filter(|conn| &conn.provider == provider)
            .cloned()
            .collect();
        if of_provider.is_empty() {
            return not_found(format!("no connections for provider '{provider}'"));
        }
        if connections.is_empty() {
            connections = of_provider;
        } else if connections.iter().any(|conn| &conn.provider != provider) {
            return bad_request("connection_ids and provider name different connections; send one");
        }
    }
    if connections.is_empty() {
        return bad_request("connection_ids or provider is required");
    }
    for conn in &connections {
        if let Err(e) =
            crate::server::admin::internal_connection_mutation_gate(&state, &headers, conn)
        {
            state.audit("proxy.distribute", "internal connection refused for admin key", false);
            return e.into();
        }
    }
    // Resolve proxies by id, or the enabled tunnel pool when omitted.
    let proxy_ids = match id_list(&body, &["proxy_ids", "proxyIds"]) {
        Ok(ids) => ids,
        Err(error) => return bad_request(error),
    };
    // One snapshot for rows + probe metadata, so liveness is judged on the
    // same state the dial URLs come from.
    let store_file = state.proxies.snapshot();
    let now = now_ms();
    let mut candidates: Vec<(String, String, ProxyLiveness)> = Vec::new();
    let mut skipped_invalid = 0usize;
    match &proxy_ids {
        Some(ids) => {
            if ids.is_empty() {
                return bad_request("proxy_ids must name at least one proxy");
            }
            for id in ids {
                let Some(proxy) = store_file.get(id) else {
                    return not_found(format!("proxy '{id}' not found"));
                };
                if !proxy.enabled {
                    return bad_request(format!("proxy '{id}' is disabled"));
                }
                if !proxy.kind.is_tunnel() {
                    return bad_request(format!(
                        "proxy '{id}' is a cf_relay, not a per-account tunnel exit"
                    ));
                }
                match proxy.dial_url() {
                    Ok(url) => candidates.push((
                        proxy.id.clone(),
                        url,
                        proxy.liveness_at(store_file.probe_meta.get(&proxy.id), now),
                    )),
                    Err(error) => return bad_request(format!("proxy '{id}': {error}")),
                }
            }
        }
        None => {
            for proxy in &store_file.proxies {
                if proxy.enabled && proxy.kind.is_tunnel() {
                    match proxy.dial_url() {
                        Ok(url) => candidates.push((
                            proxy.id.clone(),
                            url,
                            proxy.liveness_at(store_file.probe_meta.get(&proxy.id), now),
                        )),
                        Err(_) => skipped_invalid += 1,
                    }
                }
            }
            if candidates.is_empty() && skipped_invalid == 0 {
                return bad_request("proxy pool is empty: no enabled tunnel proxies stored");
            }
        }
    }
    let mut selection = select_distribute_proxies(candidates);
    selection.skipped.invalid = skipped_invalid;
    if selection.proxies.is_empty() {
        state.audit(
            "proxy.distribute",
            format!(
                "assigned=0 no alive proxies skipped={}",
                selection.skipped.describe()
            ),
            false,
        );
        return bad_request(format!(
            "no alive proxies to distribute: {} skipped ({}); nothing was assigned \
             — test the proxies or add a working one first",
            selection.skipped.total(),
            selection.skipped.describe()
        ));
    }
    let proxies = selection.proxies;
    let targets: Vec<(String, String)> = connections
        .iter()
        .map(|conn| (conn.id.clone(), conn.provider.clone()))
        .collect();
    let plan = plan_distribute(&targets, &proxies, rotate);
    for assignment in &plan {
        let target = connections
            .iter()
            .find(|c| c.id == assignment.connection_id);
        let current = target.and_then(|c| c.proxy_url.as_deref());
        if current != Some(assignment.dial_url.as_str()) {
            if target.is_some_and(|c| c.free_lane_account) {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "rerouting egress for a free-lane account",
                ) {
                    state.audit(
                        "proxy.distribute",
                        "free-lane connection refused for admin key",
                        false,
                    );
                    return e.into();
                }
            }
            if proxy_dial_is_protected(&state, &assignment.dial_url) {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "assigning a pool proxy serving a free-lane account",
                ) {
                    state.audit(
                        "proxy.distribute",
                        "protected proxy refused for admin key",
                        false,
                    );
                    return e.into();
                }
            }
            if let Err(e) = crate::server::admin::internal_dial_gate(
                &state,
                &headers,
                true,
                Some(&assignment.dial_url),
                "assigning an internal pool proxy",
            ) {
                state.audit(
                    "proxy.distribute",
                    "internal proxy refused for admin key",
                    false,
                );
                return e.into();
            }
        }
    }
    // Apply in one batch persist: per-account upsert clones and
    // rewrites the whole connection store each time, which at import
    // scale reads as a hang. Batch is all-or-nothing by construction.
    let updated: Vec<_> = plan
        .iter()
        .map(|assignment| {
            let mut conn = connections
                .iter()
                .find(|conn| conn.id == assignment.connection_id)
                .expect("planned connection exists")
                .clone();
            conn.proxy_url = Some(assignment.dial_url.clone());
            conn
        })
        .collect();
    if let Err(error) = state.provider_connections.upsert_many(updated) {
        state.audit(
            "proxy.distribute",
            format!("assigned=0 persist failed: {error}"),
            false,
        );
        return crate::errors::ApiError::new(
            500,
            format!("distribute persist failed, nothing changed: {error}"),
        )
        .into();
    }
    let applied = plan;
    let mut providers: Vec<String> = Vec::new();
    for assignment in &applied {
        if !providers.contains(&assignment.provider) {
            providers.push(assignment.provider.clone());
        }
    }
    for provider in &providers {
        crate::server::admin::refresh_account_pool(&state, provider);
    }
    state.audit(
        "proxy.distribute",
        format!(
            "assigned={} proxies={} rotate={rotate} skipped={} fallback={}",
            applied.len(),
            proxies.len(),
            selection.skipped.describe(),
            selection.fallback
        ),
        true,
    );
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "assigned": applied.len(),
            "rotate": rotate,
            "selection": if selection.fallback { "not_known_dead" } else { "recently_ok" },
            "skipped": {
                "total": selection.skipped.total(),
                "dead": selection.skipped.dead,
                "stale": selection.skipped.stale,
                "untested": selection.skipped.untested,
                "invalid": selection.skipped.invalid,
            },
            "assignments": applied.iter().map(|a| serde_json::json!({
                "connection_id": a.connection_id,
                "provider": a.provider,
                "proxy_id": a.proxy_id,
                "proxy_url": mask_proxy_url(&a.dial_url),
            })).collect::<Vec<_>>(),
        })),
    )
        .into_response()
}

/// `PATCH /v1/proxies/{id}` — partial update. An absent key is unchanged; an
/// explicit `null` clears a credential.
pub async fn proxies_patch(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let Some(before) = state.proxies.get(&id) else {
        return not_found(format!("proxy '{id}' not found"));
    };
    let patch: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(patch) => patch,
        Err(error) => return bad_request(format!("invalid body: {error}")),
    };
    // Retargeting a pool proxy at an internal host is operator-tier
    // (see `proxies_create`); an unchanged internal dial identity
    // edited by an admin key still passes.
    let mut candidate = before.clone();
    if let Err(error) = apply_proxy_patch(&mut candidate, &patch) {
        state.audit("proxy.patch", format!("id={id} failed"), false);
        return bad_request(error);
    }
    candidate.id = id.clone();
    if let Err(error) = candidate.normalize() {
        state.audit("proxy.patch", format!("id={id} failed"), false);
        return bad_request(error);
    }
    let changed = proxy_dial_identity(&before) != proxy_dial_identity(&candidate);
    if let Err(e) = crate::server::admin::internal_dial_gate(
        &state,
        &headers,
        changed,
        Some(&candidate.url),
        "creating or retargeting an internal pool proxy",
    ) {
        state.audit(
            "proxy.patch",
            format!("id={id} internal pool proxy refused for admin key"),
            false,
        );
        return e.into();
    }
    if changed && proxy_dial_is_internal(&before) {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "retargeting an internal pool proxy",
        ) {
            return e.into();
        }
    }
    if candidate.enabled != before.enabled
        && (proxy_dial_is_internal(&before) || proxy_dial_is_internal(&candidate))
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "enabling or disabling an internal pool proxy",
        ) {
            return e.into();
        }
    }
    if (changed || candidate.enabled != before.enabled) && proxy_affects_internal(&state, &id) {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    if (changed || candidate.enabled != before.enabled) && proxy_affects_designated(&state, &id) {
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    match state.proxies.patch(&id, &patch) {
        Ok(proxy) => {
            state.audit("proxy.patch", format!("id={id}"), true);
            (
                axum::http::StatusCode::OK,
                Json(state.proxies.masked_record(&proxy)),
            )
                .into_response()
        }
        Err(error) => {
            state.audit("proxy.patch", format!("id={id} failed"), false);
            bad_request(error)
        }
    }
}

/// `DELETE /v1/proxies/{id}` — remove, and drop every reference to it so no
/// assignment is left pointing at a record that cannot be dialled.
pub async fn proxies_delete(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    if proxy_affects_internal(&state, &id) {
        if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    if proxy_affects_designated(&state, &id) {
        if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
            return e.into();
        }
    }
    // Deleting the internal record itself is operator-tier even when
    // it only ever served public connections.
    if state
        .proxies
        .get(&id)
        .as_ref()
        .is_some_and(proxy_dial_is_internal)
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "deleting an internal pool proxy",
        ) {
            return e.into();
        }
    }
    let (deleted, unassigned_providers, upstream_disabled) = match state.proxies.remove(&id) {
        Ok(result) => result,
        Err(error) => return bad_request(error),
    };
    if !deleted {
        return not_found(format!("proxy '{id}' not found"));
    }
    state.audit(
        "proxy.remove",
        format!(
            "id={id} unassigned={} upstream_disabled={upstream_disabled}",
            unassigned_providers.len()
        ),
        true,
    );
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "deleted": true,
            "unassigned_providers": unassigned_providers,
            "upstream_disabled": upstream_disabled,
        })),
    )
        .into_response()
}

/// `POST /v1/proxies/{id}/test` — GET a probe URL through the proxy (2 s connect /
/// 3 s total ceiling, whatever the dispatch timeouts say), and persist what happened (latency on success, error on failure,
/// `last_probe_ms` + state always). A proxy that is not in service — master
/// switch off, record disabled, chain disabled/unavailable — is not dialled
/// and never reported `ok`; see [`ProbeOutcome`] for the state/scope fields.
///
/// Body (optional): `{"url": "https://…"}` to override the default probe.
pub async fn proxies_test(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let Some(proxy_record) = state.proxies.get(&id) else {
        return not_found(format!("proxy '{id}' not found"));
    };
    let request: serde_json::Value = match crate::parse_json_object_body(&body) {
        Ok(request) => request,
        Err(e) => return bad_request(e),
    };
    let probe_url = request
        .get("url")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .unwrap_or(DEFAULT_PROBE_URL)
        .to_string();
    match reqwest::Url::parse(&probe_url) {
        Ok(url) if matches!(url.scheme(), "http" | "https") => {}
        _ => return bad_request("probe url must be http(s)"),
    }
    // Dialing an internal proxy, or probing an internal target
    // through any proxy, is operator-tier egress.
    let dial = proxy_record.dial_url().unwrap_or_else(|_| proxy_record.url.clone());
    // The probe plan composes the record with the global chain: an
    // internal chain hop is dialed too, whichever record is tested.
    let chain = state.proxies.upstream();
    let chain_dial = if chain.enabled {
        chain
            .proxy_id
            .as_deref()
            .and_then(|chain_id| state.proxies.get(chain_id))
            .map(|record| record.dial_url().unwrap_or_else(|_| record.url.clone()))
    } else {
        None
    };
    let mut targets = vec![&dial, &probe_url];
    if let Some(chain_dial) = &chain_dial {
        targets.push(chain_dial);
    }
    for target in targets {
        if let Err(e) = crate::server::admin::internal_dial_gate(
            &state, &headers, true, Some(target), "testing an internal pool proxy",
        ) {
            return e.into();
        }
    }
    if proxy_test_affects_designated(&state, &id, &dial, chain_dial.as_deref()) {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "testing a pool proxy serving a free-lane account",
        ) {
            return e.into();
        }
    }
    let check_state = state.clone();
    let check_headers = headers.clone();
    let check_id = id.clone();
    let check_probe_url = probe_url.clone();
    match state
        .proxies
        .probe_checked(
            &id,
            &probe_url,
            state.config.connect_timeout_ms,
            state.config.request_timeout_ms,
            move |record, chain_hop| {
                let dial = record.dial_url().unwrap_or_else(|_| record.url.clone());
                let chain_dial = chain_hop
                    .map(|hop| hop.dial_url().unwrap_or_else(|_| hop.url.clone()));
                let mut targets = vec![dial.as_str(), check_probe_url.as_str()];
                if let Some(chain_dial) = &chain_dial {
                    targets.push(chain_dial.as_str());
                }
                targets.iter().all(|target| {
                    crate::server::admin::internal_dial_gate(
                        &check_state,
                        &check_headers,
                        true,
                        Some(target),
                        "testing an internal pool proxy",
                    )
                    .is_ok()
                }) && (!proxy_test_affects_designated(
                    &check_state,
                    &check_id,
                    &dial,
                    chain_dial.as_deref(),
                ) || crate::server::auth::require_not_admin_key(
                    &check_state,
                    &check_headers,
                    "testing a pool proxy serving a free-lane account",
                )
                .is_ok())
            },
        )
        .await
    {
        Ok(outcome) => (axum::http::StatusCode::OK, Json(outcome)).into_response(),
        Err(error) if error == PROBE_REFUSED => {
            match crate::server::auth::require_not_admin_key(
                &state,
                &headers,
                "testing a pool proxy serving a free-lane account",
            ) {
                Err(e) => e.into(),
                Ok(()) => bad_request(error),
            }
        }
        Err(error) => bad_request(error),
    }
}

/// `GET /v1/proxies/upstream` — the gateway-wide chain.
pub async fn upstream_get(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    (
        axum::http::StatusCode::OK,
        Json(upstream_json(&state.proxies)),
    )
        .into_response()
}

/// `PUT /v1/proxies/upstream` — `{enabled, proxy_id}`. Enabling without a
/// proxy that exists is refused: an enabled chain that resolves to nothing
/// would fail every request closed.
pub async fn upstream_put(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let mut chain: UpstreamChain = match serde_json::from_slice(&body) {
        Ok(chain) => chain,
        Err(error) => return bad_request(format!("invalid upstream chain: {error}")),
    };
    // The store trims before writing: judge the trimmed identity,
    // or a padded id slips the pool/protected gates and the
    // current-chain comparison, then arms the real record.
    chain.proxy_id = chain
        .proxy_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    {
        let current = state.proxies.upstream();
        let cur = if current.enabled { current.proxy_id.as_deref() } else { None };
        let next = if chain.enabled { chain.proxy_id.as_deref() } else { None };
        if chain.enabled {
            if let Err(e) = pool_assignment_gate(&state, &headers, chain.proxy_id.as_deref(), cur) {
                return e.into();
            }
            if let Err(e) =
                protected_assignment_gate(&state, &headers, chain.proxy_id.as_deref(), cur)
            {
                return e.into();
            }
        }
        // Assigning, changing, or clearing the global chain reroutes
        // every internal connection too.
        if next != cur {
            if let Err(e) = crate::server::admin::internal_reroute_gate(&state, &headers, None) {
                return e.into();
            }
            if let Err(e) = crate::server::admin::designated_reroute_gate(&state, &headers, None) {
                return e.into();
            }
            if cur
                .and_then(|id| state.proxies.get(id))
                .as_ref()
                .is_some_and(proxy_dial_is_internal)
            {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "clearing or changing an internal upstream proxy chain",
                ) {
                    return e.into();
                }
            }
        }
    }
    let detail = format!(
        "enabled={} proxy_id={}",
        chain.enabled,
        chain.proxy_id.as_deref().unwrap_or("-")
    );
    match state.proxies.set_upstream(chain) {
        Ok(_) => {
            state.audit("proxy.upstream", detail, true);
            (
                axum::http::StatusCode::OK,
                Json(upstream_json(&state.proxies)),
            )
                .into_response()
        }
        Err(error) => {
            state.audit("proxy.upstream", format!("{detail} failed"), false);
            bad_request(error)
        }
    }
}

/// `GET /v1/providers/{provider}/proxy` — the provider-level assignment
/// (precedence tier 2, between the account's own URL and the global chain).
pub async fn provider_proxy_get(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(provider): Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let proxy_id = state.proxies.provider_proxy(&provider);
    let proxy = proxy_id
        .as_deref()
        .and_then(|id| state.proxies.get(id))
        .map(|record| state.proxies.masked_record(&record));
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "provider": provider,
            "proxy_id": proxy_id,
            "proxy": proxy,
        })),
    )
        .into_response()
}

/// `PUT /v1/providers/{provider}/proxy` — `{proxy_id: "proxy-…" | null}`.
pub async fn provider_proxy_put(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(provider): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    // The store trims before writing: judge the trimmed identity,
    // or a padded path slips the gates and writes the real row.
    let provider = provider.trim().to_string();
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let body: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return bad_request(format!("invalid body: {error}")),
    };
    let proxy_id = match body.get("proxy_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match value.as_str().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => Some(id.to_string()),
            None => return bad_request("proxy_id must be a string or null"),
        },
    };
    if let Err(e) = pool_assignment_gate(
        &state, &headers, proxy_id.as_deref(),
        state.proxies.provider_proxy(&provider).as_deref(),
    ) {
        return e.into();
    }
    if let Err(e) = protected_assignment_gate(
        &state, &headers, proxy_id.as_deref(),
        state.proxies.provider_proxy(&provider).as_deref(),
    ) {
        return e.into();
    }
    if proxy_id.as_deref() != state.proxies.provider_proxy(&provider).as_deref() {
        if let Err(e) =
            crate::server::admin::internal_reroute_gate(&state, &headers, Some(&provider))
        {
            return e.into();
        }
        if let Err(e) =
            crate::server::admin::designated_reroute_gate(&state, &headers, Some(&provider))
        {
            return e.into();
        }
        // Clearing/changing away from an internal assignment is
        // operator-tier even with no connection on the provider.
        if state
            .proxies
            .provider_proxy(&provider)
            .as_deref()
            .and_then(|id| state.proxies.get(id))
            .as_ref()
            .is_some_and(proxy_dial_is_internal)
        {
            if let Err(e) = crate::server::auth::require_not_admin_key(
                &state,
                &headers,
                "clearing or changing an internal provider proxy assignment",
            ) {
                return e.into();
            }
        }
    }
    match state
        .proxies
        .set_provider_proxy(&provider, proxy_id.as_deref())
    {
        Ok(()) => {
            state.audit(
                "proxy.provider_assign",
                format!(
                    "provider={provider} proxy_id={}",
                    proxy_id.as_deref().unwrap_or("-")
                ),
                true,
            );
            { drop(_gate); provider_proxy_get(State(state), headers, Path(provider)).await }
        }
        Err(error) => {
            state.audit(
                "proxy.provider_assign",
                format!("provider={provider} failed"),
                false,
            );
            bad_request(error)
        }
    }
}

/// pin (the tier a Cloudflare relay needs; a tunnel can also ride the
/// connection's own `proxy_url`, which outranks the pin when set).
pub async fn account_proxy_get(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(connection_id): Path<String>,
) -> Response {
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let proxy_id = state.proxies.account_proxy(&connection_id);
    let proxy = proxy_id
        .as_deref()
        .and_then(|id| state.proxies.get(id))
        .map(|record| state.proxies.masked_record(&record));
    (
        axum::http::StatusCode::OK,
        Json(serde_json::json!({
            "connection_id": connection_id,
            "proxy_id": proxy_id,
            "proxy": proxy,
        })),
    )
        .into_response()
}

/// `PUT /v1/proxies/account/{connection_id}` — `{proxy_id: "proxy-…" | null}`.
pub async fn account_proxy_put(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(connection_id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let connection_id = connection_id.trim().to_string();
    if let Some(response) = require_management_or_reply(&state, &headers) {
        return response;
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let body: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(body) => body,
        Err(error) => return bad_request(format!("invalid body: {error}")),
    };
    let proxy_id = match body.get("proxy_id") {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => match value.as_str().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => Some(id.to_string()),
            None => return bad_request("proxy_id must be a string or null"),
        },
    };
    match state.provider_connections.get(&connection_id) {
        Some(conn) => {
            if let Err(e) =
                crate::server::admin::internal_connection_mutation_gate(&state, &headers, &conn)
            {
                return e.into();
            }
            if conn.free_lane_account
                && proxy_id.as_deref() != state.proxies.account_proxy(&connection_id).as_deref()
            {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "rerouting egress for a free-lane account",
                ) {
                    return e.into();
                }
            }
        }
        // Assigning a pin to a connection that does not exist yet
        // pre-arms egress for whatever later takes that id. Clearing
        // a dangling pin stays allowed.
        None if proxy_id.is_some() => {
            return not_found(format!("connection '{connection_id}' not found"));
        }
        None => {
            // Clearing a dangling internal pin is still an internal
            // egress mutation; a public dangling pin is cleanup.
            if state
                .proxies
                .account_proxy(&connection_id)
                .as_deref()
                .and_then(|id| state.proxies.get(id))
                .as_ref()
                .is_some_and(proxy_dial_is_internal)
            {
                if let Err(e) = crate::server::auth::require_not_admin_key(
                    &state,
                    &headers,
                    "clearing an internal account proxy pin",
                ) {
                    return e.into();
                }
            }
        }
    }
    if let Err(e) = pool_assignment_gate(
        &state, &headers, proxy_id.as_deref(),
        state.proxies.account_proxy(&connection_id).as_deref(),
    ) {
        return e.into();
    }
    if let Err(e) = protected_assignment_gate(
        &state, &headers, proxy_id.as_deref(),
        state.proxies.account_proxy(&connection_id).as_deref(),
    ) {
        return e.into();
    }
    match state
        .proxies
        .set_account_proxy(&connection_id, proxy_id.as_deref())
    {
        Ok(()) => {
            // Delete+clear may have raced the existence check:
            // never leave a pin armed for a vanished connection.
            if proxy_id.is_some()
                && state.provider_connections.get(&connection_id).is_none()
            {
                let _ = state.proxies.set_account_proxy(&connection_id, None);
                return not_found(format!("connection '{connection_id}' not found"));
            }
            state.audit(
                "proxy.account_assign",
                format!(
                    "connection={connection_id} proxy_id={}",
                    proxy_id.as_deref().unwrap_or("-")
                ),
                true,
            );
            { drop(_gate); account_proxy_get(State(state), headers, Path(connection_id)).await }
        }
        Err(error) => {
            state.audit(
                "proxy.account_assign",
                format!("connection={connection_id} failed"),
                false,
            );
            bad_request(error)
        }
    }
}

#[cfg(test)]
mod store_tests {
    use super::*;

    #[test]
    fn proxy_identity_never_panics_on_multibyte_after_percent() {
        let _ = normalized_proxy_identity("http://user%a\u{e9}:pw@127.0.0.1:3128");
        let _ = canonical_proxy_host("%a\u{e9}example.com");
        assert_eq!(crate::percent_decode("%a\u{e9}", false), "%a\u{e9}");
    }

    #[test]
    fn distribute_plans_round_robin_by_id() {
        let conns: Vec<(String, String)> = (0..5)
            .map(|i| (format!("conn-{i}"), "prov".to_string()))
            .collect();
        let proxies = vec![
            ("proxy-a".to_string(), "http://user:pw-a@127.0.0.1:3128".to_string()),
            ("proxy-b".to_string(), "socks5://user:pw-b@127.0.0.1:1080".to_string()),
        ];
        let plan = plan_distribute(&conns, &proxies, true);
        let ids: Vec<&str> = plan.iter().map(|a| a.proxy_id.as_str()).collect();
        assert_eq!(ids, ["proxy-a", "proxy-b", "proxy-a", "proxy-b", "proxy-a"]);
        // The plan carries the real dial URL server-side, never a mask.
        assert!(plan[0].dial_url.contains("pw-a"));
        let shared = plan_distribute(&conns, &proxies, false);
        assert!(shared.iter().all(|a| a.proxy_id == "proxy-a"));
        assert!(plan_distribute(&conns, &[], true).is_empty());
        assert!(plan_distribute(&[], &proxies, true).is_empty());
    }

    fn probe_meta(state: &str, last_probe_ms: u64) -> ProbeMeta {
        ProbeMeta {
            last_probe_ms,
            state: state.to_string(),
            target_url: None,
            target_host: None,
            exit_host: None,
            exit_ip: None,
            chain_proxy_id: None,
            detail: None,
        }
    }

    #[test]
    fn liveness_reads_the_last_verdict() {
        let now = 10 * PROBE_OK_TTL_MS;
        let mut proxy = record("proxy-a", ProxyKind::Http, "http://127.0.0.1:3128");
        // Never branded either way.
        assert_eq!(proxy.liveness_at(None, now), ProxyLiveness::Untested);
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("proxies_disabled", now)), now),
            ProxyLiveness::Untested,
            "a gated probe says nothing about the record"
        );
        // Recent success is alive, old success is stale.
        proxy.last_ok_ms = Some(now - 1_000);
        assert_eq!(proxy.liveness_at(None, now), ProxyLiveness::Alive);
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("chain_failed", now)), now),
            ProxyLiveness::Alive,
            "reachable alone, only the chain path failed"
        );
        proxy.last_ok_ms = Some(now - PROBE_OK_TTL_MS - 1);
        assert_eq!(proxy.liveness_at(None, now), ProxyLiveness::Stale);
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("ok", now - PROBE_OK_TTL_MS - 1)), now),
            ProxyLiveness::Stale
        );
        // A failure verdict is dead even with an older success on the row,
        // and a later gated probe does not wash it off.
        proxy.last_error = Some("connection refused".to_string());
        assert_eq!(proxy.liveness_at(None, now), ProxyLiveness::Dead);
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("proxies_disabled", now)), now),
            ProxyLiveness::Dead
        );
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("failed", now)), now),
            ProxyLiveness::Dead
        );
        // A fresh ok verdict supersedes a stored error.
        assert_eq!(
            proxy.liveness_at(Some(&probe_meta("ok", now)), now),
            ProxyLiveness::Alive
        );
    }

    #[test]
    fn distribute_selection_never_hands_out_dead_exits() {
        let candidate = |id: &str, liveness: ProxyLiveness| {
            (id.to_string(), format!("http://{id}.example:3128"), liveness)
        };
        // Recently-ok wins outright; dead, stale and untested are skipped
        // and counted by reason.
        let selection = select_distribute_proxies(vec![
            candidate("dead", ProxyLiveness::Dead),
            candidate("alive", ProxyLiveness::Alive),
            candidate("stale", ProxyLiveness::Stale),
            candidate("untested", ProxyLiveness::Untested),
        ]);
        assert_eq!(
            selection.proxies,
            [("alive".to_string(), "http://alive.example:3128".to_string())]
        );
        assert!(!selection.fallback);
        assert_eq!(selection.skipped.total(), 3);
        assert_eq!(selection.skipped.describe(), "1 dead, 1 stale, 1 untested");

        // Nothing recently ok: stale/untested (not known dead) are used so a
        // never-tested pool still distributes, dead still skipped.
        let selection = select_distribute_proxies(vec![
            candidate("dead", ProxyLiveness::Dead),
            candidate("stale", ProxyLiveness::Stale),
            candidate("untested", ProxyLiveness::Untested),
        ]);
        assert_eq!(selection.proxies.len(), 2);
        assert!(selection.fallback);
        assert_eq!(selection.skipped.describe(), "1 dead");

        // All dead: empty selection, counts name why. The handler turns
        // this into an error instead of assigning a dead exit.
        let selection = select_distribute_proxies(vec![
            candidate("dead-a", ProxyLiveness::Dead),
            candidate("dead-b", ProxyLiveness::Dead),
        ]);
        assert!(selection.proxies.is_empty());
        assert_eq!(selection.skipped.total(), 2);
        assert_eq!(selection.skipped.describe(), "2 dead");
    }

    #[test]
    fn debug_output_never_carries_secrets() {
        let mut proxy = record("proxy-a", ProxyKind::Http, "http://user:canary-pw@127.0.0.1:3128");
        proxy.password = Some("canary-pw".into());
        proxy.relay_token = Some("canary-relay".into());
        let rendered = format!("{proxy:?}");
        assert!(!rendered.contains("canary"), "{rendered}");

        let account = crate::state::AccountCredential {
            free_lane_account: false,
            connection_id: "conn-a".into(),
            name: "a".into(),
            api_key: Some("canary-key".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            proxy_url: Some("http://user:canary-pw@127.0.0.1:3128".into()),
        };
        let rendered = format!("{account:?}");
        assert!(!rendered.contains("canary"), "{rendered}");

        let mut connection = crate::server::providers_admin::ProviderConnection::default();
        connection.api_key = Some("canary-key".into());
        connection.proxy_url = Some("socks5://user:canary-pw@127.0.0.1:1080".into());
        let rendered = format!("{connection:?}");
        assert!(!rendered.contains("canary"), "{rendered}");
    }

    fn temp_store() -> (tempfile::TempDir, ProxyStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = ProxyStore::new(dir.path());
        (dir, store)
    }

    fn record(id: &str, kind: ProxyKind, url: &str) -> Proxy {
        Proxy {
            id: id.to_string(),
            name: String::new(),
            kind,
            url: url.to_string(),
            username: None,
            password: None,
            relay_token: None,
            enabled: true,
            last_ok_ms: None,
            last_error: None,
            latency_ms: None,
        }
    }

    /// A throwaway origin that answers any request with 204 and closes. Enough
    /// to prove a probe went through the proxy without touching the network.
    fn spawn_http_proxy_stub() -> u16 {
        spawn_http_proxy_stub_response(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
    }

    fn spawn_http_proxy_stub_response(response: &'static [u8]) -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for stream in listener.incoming().take(4) {
                let Ok(mut stream) = stream else { continue };
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response);
                let _ = stream.flush();
            }
        });
        port
    }

    #[test]
    fn concurrent_writers_do_not_lose_updates() {
        let (dir, store) = temp_store();
        let store = Arc::new(store);
        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for n in 0..8 {
            let store = store.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                store
                    .upsert(record(
                        &format!("proxy-{n}"),
                        ProxyKind::Http,
                        "http://127.0.0.1:3128",
                    ))
                    .unwrap();
                store
                    .set_provider_proxy(&format!("provider-{n}"), Some(&format!("proxy-{n}")))
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert_eq!(store.all_unmasked().len(), 8, "no upsert may be lost");
        assert_eq!(store.provider_assignments().len(), 8);
        // Path/query after a credentialled authority are dropped too.
        let with_path = sanitize_credentialled_name(
            "socks5://alice:hunter2@[2001:db8::1]:1080/secret-path?token=abc 2",
        );
        for leak in ["hunter2", "alice", "secret-path", "token=abc", "db8"] {
            assert!(!with_path.contains(leak), "{leak} leaked: {with_path}");
        }
        assert!(with_path.ends_with(" 2"), "{with_path}");
        let reopened = ProxyStore::new(dir.path());
        assert_eq!(reopened.all_unmasked().len(), 8, "disk matches memory");
        assert_eq!(reopened.provider_assignments().len(), 8);
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "no temp files survive: {leftovers:?}");
    }

    #[test]
    fn the_store_round_trips_and_writes_atomically() {
        let (dir, store) = temp_store();
        let first = record("proxy-a", ProxyKind::Http, "http://user:pw@127.0.0.1:3128");
        store.upsert(first.clone()).unwrap();
        store
            .upsert(record("proxy-b", ProxyKind::Socks5, "socks5h://127.0.0.1:1080"))
            .unwrap();
        store
            .set_provider_proxy("openai", Some("proxy-a"))
            .unwrap();
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-b".to_string()),
            })
            .unwrap();

        // No temp file survives a write: the rename is the commit point.
        assert!(!dir.path().join("proxies.tmp").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(PROXY_STORE_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "the store holds proxy passwords");
        }

        let reopened = ProxyStore::new(dir.path());
        assert_eq!(reopened.all_unmasked().len(), 2);
        // The store gives an unnamed proxy its id as the display name, so the
        // dashboard never renders a blank row. That is the contract; compare
        // against it rather than against the empty name the caller passed.
        let mut expected = first.clone();
        expected.name = "proxy-a".to_string();
        assert_eq!(reopened.get("proxy-a").unwrap(), expected);
        assert_eq!(reopened.provider_proxy("openai").as_deref(), Some("proxy-a"));
        assert_eq!(reopened.upstream().proxy_id.as_deref(), Some("proxy-b"));
        assert!(reopened.upstream().enabled);

        // A second write replaces the document rather than appending to it.
        assert!(reopened.remove("proxy-b").unwrap().0);
        let again = ProxyStore::new(dir.path());
        assert_eq!(again.all_unmasked().len(), 1);
        assert!(!again.upstream().enabled, "the deleted chain proxy disables the chain");
    }

    #[test]
    fn credentials_never_echo_in_a_masked_view() {
        let (_dir, store) = temp_store();
        let mut proxy = record("proxy-secret", ProxyKind::Http, "http://relay.example:3128");
        proxy.username = Some("alice".to_string());
        proxy.password = Some("hunter2".to_string());
        store.upsert(proxy).unwrap();
        let mut relay = record("proxy-relay", ProxyKind::CfRelay, "https://relay.example");
        relay.relay_token = Some("relay-s3cret".to_string());
        store.upsert(relay).unwrap();

        let rendered = serde_json::to_string(&store.list_masked()).unwrap();
        for secret in ["hunter2", "relay-s3cret", "alice"] {
            assert!(!rendered.contains(secret), "GET leaked {secret}: {rendered}");
        }
        assert!(rendered.contains("\"has_password\":true"));
        assert!(rendered.contains("\"has_relay_token\":true"));
        // The stored record still has them: only the view is masked.
        assert_eq!(store.get("proxy-secret").unwrap().password.as_deref(), Some("hunter2"));
    }

    #[test]
    fn patch_keeps_credentials_unless_told_to_clear_them() {
        let (_dir, store) = temp_store();
        let mut proxy = record("proxy-p", ProxyKind::Http, "http://127.0.0.1:3128");
        proxy.username = Some("alice".to_string());
        proxy.password = Some("hunter2".to_string());
        store.upsert(proxy).unwrap();

        let patched = store
            .patch("proxy-p", &serde_json::json!({"name": "office"}))
            .unwrap();
        assert_eq!(patched.name, "office");
        assert_eq!(patched.password.as_deref(), Some("hunter2"));

        let cleared = store
            .patch("proxy-p", &serde_json::json!({"password": null}))
            .unwrap();
        assert!(cleared.password.is_none());
        assert_eq!(cleared.username.as_deref(), Some("alice"));
    }

    #[test]
    fn a_record_whose_kind_contradicts_its_url_is_refused() {
        let (_dir, store) = temp_store();
        let error = store
            .upsert(record("proxy-x", ProxyKind::Http, "socks5h://127.0.0.1:1080"))
            .unwrap_err();
        assert!(error.contains("does not match"), "{error}");
        let error = store
            .upsert(record("proxy-y", ProxyKind::CfRelay, "ftp://relay.example"))
            .unwrap_err();
        assert!(error.contains("http(s)") || error.contains("scheme"), "{error}");
        assert!(store.all_unmasked().is_empty(), "a refused record is not stored");
    }

    #[test]
    fn credentialled_url_names_are_rejected_including_the_batch_prefix_path() {
        let (_dir, store) = temp_store();
        // Direct paste as the name, the batch-add shape ("<prefix> <n>" with a
        // credentialled URL as the prefix), and an embedded URL in a label.
        for name in [
            "socks5://alice:hunter2@exit.example:1080",
            "socks5://alice:hunter2@exit.example:1080 1",
            "backup http://alice:hunter2@exit.example:3128 (eu)",
            "https://alice:hunter2@relay.example",
        ] {
            let mut proxy = record("proxy-named", ProxyKind::Http, "http://127.0.0.1:3128");
            proxy.name = name.to_string();
            let error = store.upsert(proxy).unwrap_err();
            assert!(error.contains("credentialled URL"), "{name}: {error}");
            assert!(
                !error.contains("hunter2"),
                "error echoes the secret: {error}"
            );
            assert!(!error.contains("alice"), "error echoes the secret: {error}");
        }
        // A credentialled id is the same leak through a different field.
        let error = store
            .upsert(record(
                "socks5://alice:hunter2@exit.example:1080",
                ProxyKind::Http,
                "http://127.0.0.1:3128",
            ))
            .unwrap_err();
        assert!(error.contains("credentialled URL"), "{error}");
        assert!(
            store.all_unmasked().is_empty(),
            "a refused record is not stored"
        );

        // Plain labels, a credential-free URL label, and an @ in a path are fine.
        for name in [
            "office 1",
            "http://exit.example:3128 backup",
            "http://exit.example/@alice",
        ] {
            let mut proxy = record("proxy-plain", ProxyKind::Http, "http://127.0.0.1:3128");
            proxy.name = name.to_string();
            store.upsert(proxy).unwrap();
        }
    }

    #[test]
    fn a_stored_credentialled_name_is_sanitized_on_read() {
        // A row written before the normalize rejection existed: load must
        // sanitize it, the masked view must never echo it, and an unrelated
        // patch must still work (the cleaned name passes normalize).
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(PROXY_STORE_FILE),
            serde_json::json!({
                "proxies": [{
                    "id": "proxy-legacy",
                    "name": "socks5://alice:hunter2@exit.example:1080 1",
                    "kind": "socks5",
                    "url": "socks5://alice:hunter2@exit.example:1080",
                    "enabled": true
                }]
            })
            .to_string(),
        )
        .unwrap();
        let store = ProxyStore::new(dir.path());
        let rendered = serde_json::to_string(&store.list_masked()).unwrap();
        for secret in ["hunter2", "alice"] {
            assert!(
                !rendered.contains(secret),
                "GET leaked {secret}: {rendered}"
            );
        }
        let view = &store.list_masked()[0];
        assert!(
            view["name"].as_str().unwrap().ends_with(" 1"),
            "batch suffix survives sanitizing: {view}"
        );
        // A directly-constructed record is sanitized by masked() too, and
        // Debug never carries the name's credentials.
        let mut direct = record("proxy-direct", ProxyKind::Http, "http://127.0.0.1:3128");
        direct.name = "http://alice:hunter2@exit.example:3128".to_string();
        assert!(!direct.masked().to_string().contains("hunter2"));
        assert!(!format!("{direct:?}").contains("hunter2"));
        // The legacy row can still be patched; the cleaned name is what persists.
        let patched = store
            .patch("proxy-legacy", &serde_json::json!({"enabled": false}))
            .unwrap();
        assert!(!patched.name.contains("hunter2"), "{}", patched.name);
        let reopened = ProxyStore::new(dir.path());
        assert!(!reopened
            .get("proxy-legacy")
            .unwrap()
            .name
            .contains("hunter2"));
    }

    #[tokio::test]
    async fn gated_probes_get_their_own_state_and_never_brand_the_record() {
        let (_dir, store) = temp_store();
        let port = spawn_http_proxy_stub();
        let url = format!("http://127.0.0.1:{port}");
        store
            .upsert(record("proxy-a", ProxyKind::Http, &url))
            .unwrap();
        store
            .upsert(record("proxy-chain", ProxyKind::Http, &url))
            .unwrap();

        // Master switch off.
        store.set_proxies_enabled(false).unwrap();
        let outcome = store
            .probe("proxy-a", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.state, "proxies_disabled");
        assert_eq!(outcome.scope, "not_probed");
        assert!(outcome.error.is_none());
        assert_eq!(outcome.target_host.as_deref(), Some("probe.invalid"));
        assert_eq!(outcome.exit_ip.as_deref(), Some("127.0.0.1"));
        store.set_proxies_enabled(true).unwrap();

        // Record disabled.
        store
            .patch("proxy-a", &serde_json::json!({"enabled": false}))
            .unwrap();
        let outcome = store
            .probe("proxy-a", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.state, "record_disabled");
        assert!(outcome.error.is_none());
        store
            .patch("proxy-a", &serde_json::json!({"enabled": true}))
            .unwrap();

        // The record is the configured chain, but the chain is disabled.
        store
            .set_upstream(UpstreamChain {
                enabled: false,
                proxy_id: Some("proxy-a".to_string()),
            })
            .unwrap();
        let outcome = store
            .probe("proxy-a", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.state, "chain_disabled");
        assert!(outcome.error.is_none());

        // The chain is enabled but its record is disabled: probing another
        // record names the chain state instead of dialling around it.
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-chain".to_string()),
            })
            .unwrap();
        store
            .patch("proxy-chain", &serde_json::json!({"enabled": false}))
            .unwrap();
        let outcome = store
            .probe("proxy-a", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.state, "chain_disabled");
        assert_eq!(outcome.chain_proxy_id.as_deref(), Some("proxy-chain"));
        assert!(outcome.error.is_none());

        // No gate branded the record failed, and every gate stamped
        // last_probe_ms with its state.
        let row = store.get("proxy-a").unwrap();
        assert!(row.last_error.is_none(), "gate branded the record: {row:?}");
        assert!(row.last_ok_ms.is_none());
        let view = store.list_masked();
        let view = view.iter().find(|v| v["id"] == "proxy-a").unwrap();
        assert_eq!(view["probe_state"], "chain_disabled");
        assert_eq!(view["probe_ok"], false);
        assert!(view["last_probe_ms"].as_u64().is_some_and(|ms| ms > 0));
    }

    #[tokio::test]
    async fn a_chain_outage_is_chain_failed_not_the_records_failure() {
        let (_dir, store) = temp_store();
        // Record: a relay whose origin is the stub, reachable on its own.
        // Chain: a dead tunnel. Combined dial fails through the chain; the
        // record-only attribution probe succeeds.
        let port = spawn_http_proxy_stub();
        store
            .upsert(record(
                "proxy-relay",
                ProxyKind::CfRelay,
                &format!("http://127.0.0.1:{port}"),
            ))
            .unwrap();
        store
            .upsert(record("proxy-chain", ProxyKind::Http, "http://127.0.0.1:1"))
            .unwrap();
        store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-chain".to_string()),
            })
            .unwrap();
        let outcome = store
            .probe("proxy-relay", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok, "the chain path is down: {outcome:?}");
        assert_eq!(outcome.state, "chain_failed");
        assert_eq!(outcome.scope, "record_via_chain");
        assert!(outcome.chain_applied);
        assert_eq!(outcome.chain_proxy_id.as_deref(), Some("proxy-chain"));
        assert_eq!(outcome.chain_exit_ip.as_deref(), Some("127.0.0.1"));
        assert!(outcome.error.is_none(), "chain outage branded the record");
        let row = store.get("proxy-relay").unwrap();
        assert!(row.last_error.is_none(), "chain outage branded the record");
        assert!(
            row.last_ok_ms.is_some(),
            "record proved reachable on its own"
        );
        let view = store.list_masked();
        let view = view.iter().find(|v| v["id"] == "proxy-relay").unwrap();
        assert_eq!(view["probe_state"], "chain_failed");
        assert_eq!(view["probe_ok"], false);
    }

    #[test]
    fn a_stale_success_expires_instead_of_reading_ok_forever() {
        let (_dir, store) = temp_store();
        store
            .upsert(record("proxy-a", ProxyKind::Http, "http://127.0.0.1:3128"))
            .unwrap();
        store.record_probe("proxy-a", Ok(12)).unwrap();
        let view = store.list_masked();
        assert_eq!(view[0]["probe_state"], "ok");
        assert_eq!(view[0]["probe_ok"], true);

        // Age the persisted probe past the TTL: the success is history now.
        {
            let mut file = store.inner.write().unwrap_or_else(|e| e.into_inner());
            let meta = file.probe_meta.get_mut("proxy-a").unwrap();
            meta.last_probe_ms = now_ms() - PROBE_OK_TTL_MS - 1;
        }
        let view = store.list_masked();
        assert_eq!(view[0]["probe_state"], "stale");
        assert_eq!(view[0]["probe_ok"], false);
        assert_eq!(view[0]["probe_stale"], true);
        assert_eq!(view[0]["last_probe_state"], "ok", "raw state is preserved");

        // A legacy row with only an old last_ok_ms expires the same way.
        let mut legacy = record("proxy-legacy", ProxyKind::Http, "http://127.0.0.1:3128");
        legacy.last_ok_ms = Some(now_ms() - PROBE_OK_TTL_MS - 1);
        let view = legacy.masked();
        assert_eq!(view["probe_state"], "stale");
        assert_eq!(view["probe_ok"], false);
    }

    #[test]
    fn an_assignment_and_a_chain_need_a_proxy_that_exists() {
        let (_dir, store) = temp_store();
        assert!(store
            .set_provider_proxy("openai", Some("proxy-missing"))
            .is_err());
        assert!(store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: None,
            })
            .is_err());
        assert!(store
            .set_upstream(UpstreamChain {
                enabled: true,
                proxy_id: Some("proxy-missing".to_string()),
            })
            .is_err());
        assert!(store.provider_assignments().is_empty());
        assert!(!store.upstream().enabled);
    }

    #[tokio::test]
    async fn the_probe_records_latency_on_success_and_the_error_on_failure() {
        let (_dir, store) = temp_store();
        let port = spawn_http_proxy_stub();
        store
            .upsert(record("proxy-ok", ProxyKind::Http, &format!("http://127.0.0.1:{port}")))
            .unwrap();
        let outcome = store
            .probe("proxy-ok", "http://probe.invalid/health", PROBE_TIMEOUT_MS, PROBE_TIMEOUT_MS)
            .await
            .unwrap();
        assert!(outcome.ok, "probe failed: {outcome:?}");
        assert_eq!(outcome.status, Some(204));
        assert_eq!(outcome.state, "ok");
        assert_eq!(outcome.scope, "record_only");
        assert_eq!(outcome.target_host.as_deref(), Some("probe.invalid"));
        assert_eq!(
            outcome.target_url.as_deref(),
            Some("http://probe.invalid/health")
        );
        assert_eq!(outcome.exit_host.as_deref(), Some("127.0.0.1"));
        assert_eq!(outcome.exit_ip.as_deref(), Some("127.0.0.1"));
        assert!(outcome.last_probe_ms > 0);
        let row = store.get("proxy-ok").unwrap();
        assert!(row.latency_ms.is_some());
        assert!(row.last_ok_ms.is_some());
        assert!(row.last_error.is_none());
        let view = store.list_masked();
        let view = view.iter().find(|v| v["id"] == "proxy-ok").unwrap();
        assert_eq!(view["probe_state"], "ok");
        assert_eq!(view["probe_ok"], true);
        assert_eq!(view["last_probe_ms"], outcome.last_probe_ms);
        assert_eq!(view["last_probe_exit_ip"], "127.0.0.1");

        // Nothing listens on port 1, so this dial is refused immediately.
        store
            .upsert(record("proxy-dead", ProxyKind::Http, "http://127.0.0.1:1"))
            .unwrap();
        let outcome = store
            .probe("proxy-dead", "http://probe.invalid/health", 1_000, 1_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        let row = store.get("proxy-dead").unwrap();
        assert!(row.last_error.is_some());
        assert!(row.last_ok_ms.is_none());
        assert!(row.latency_ms.is_none());
        // The stored error must not carry the proxy credential.
        let error = row.last_error.unwrap();
        assert!(!error.contains("hunter2"), "{error}");
    }

    #[test]
    fn probe_timeouts_fail_fast_whatever_dispatch_says() {
        // Dispatch defaults (30 s connect / 600 s request) cap hard.
        assert_eq!(
            probe_timeouts(30_000, 600_000),
            (PROBE_CONNECT_TIMEOUT_MS, PROBE_TIMEOUT_MS)
        );
        // 0 means "no timeout" for dispatch, never for a probe.
        assert_eq!(
            probe_timeouts(0, 0),
            (PROBE_CONNECT_TIMEOUT_MS, PROBE_TIMEOUT_MS)
        );
        // A caller asking for less keeps less; connect never outlives
        // the whole probe.
        assert_eq!(probe_timeouts(500, 1_000), (500, 1_000));
        assert_eq!(probe_timeouts(2_000, 1_000), (1_000, 1_000));
        assert!(PROBE_CONNECT_TIMEOUT_MS < PROBE_TIMEOUT_MS);
        assert!(PROBE_TIMEOUT_MS <= 3_000, "dead proxies must fail fast");
    }

    #[test]
    fn probe_verdict_validates_body_shape_not_just_status() {
        // The default generate_204 target: only 204 + empty is ok. A
        // 200 error/captive page answering in its place is a failure.
        assert_eq!(
            validate_probe_response(DEFAULT_PROBE_URL, 204, None, b"", false).unwrap(),
            204
        );
        for (status, body) in [
            (200, b"<html>Bad Gateway</html>".as_slice()),
            (200, b"".as_slice()),
            (204, b"not empty".as_slice()),
            (302, b"".as_slice()),
        ] {
            let err =
                validate_probe_response(DEFAULT_PROBE_URL, status, Some("text/html"), body, false)
                    .unwrap_err();
            assert!(err.contains("generate_204"), "{status}: {err}");
        }
        // Custom targets: plain 2xx is ok, error shapes are not, and a
        // final redirect proves nothing.
        let custom = "http://probe.invalid/health";
        assert_eq!(validate_probe_response(custom, 200, None, b"ok", false).unwrap(), 200);
        assert_eq!(validate_probe_response(custom, 204, None, b"", false).unwrap(), 204);
        assert_eq!(
            validate_probe_response(custom, 200, Some("application/json"), br#"{"ok":true}"#, false)
                .unwrap(),
            200
        );
        for (status, content_type, body) in [
            (200, Some("application/json"), br#"{"error":"relay unavailable"}"#.as_slice()),
            (200, Some("application/json"), br#"{"success":false,"errors":[{"code":1}]}"#.as_slice()),
            (200, Some("application/json"), br#"{"ok":false}"#.as_slice()),
            (200, Some("text/html"), b"<html><title>502 Bad Gateway</title></html>".as_slice()),
            (302, None, b"".as_slice()),
            (503, None, b"".as_slice()),
        ] {
            assert!(
                validate_probe_response(custom, status, content_type, body, false).is_err(),
                "HTTP {status} with {body:?} must not brand ok"
            );
        }
        // The body is never echoed into the persisted error.
        let err = validate_probe_response(
            custom,
            200,
            Some("application/json"),
            br#"{"error":"canary-body-secret"}"#,
            false,
        )
        .unwrap_err();
        assert!(!err.contains("canary-body-secret"), "{err}");
    }

    #[tokio::test]
    async fn a_relay_error_page_brands_the_record_failed_not_ok() {
        // The exit answers 200 with a JSON error envelope in place of
        // the target: the probe must fail and brand the record, never
        // report ok on the status line alone.
        let port = spawn_http_proxy_stub_response(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 29\r\nConnection: close\r\n\r\n{\"error\":\"relay unavailable\"}",
        );
        let (_dir, store) = temp_store();
        store
            .upsert(record(
                "proxy-error-page",
                ProxyKind::Http,
                &format!("http://127.0.0.1:{port}"),
            ))
            .unwrap();
        let outcome = store
            .probe(
                "proxy-error-page",
                "http://probe.invalid/health",
                PROBE_TIMEOUT_MS,
                PROBE_TIMEOUT_MS,
            )
            .await
            .unwrap();
        assert!(!outcome.ok, "error page branded ok: {outcome:?}");
        assert_eq!(outcome.state, "failed");
        let view = &store.list_masked()[0];
        assert_eq!(view["probe_state"], "failed");
        assert_eq!(view["probe_ok"], false);
        assert!(view["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("error body")));
    }

    #[test]
    fn account_proxy_url_counts_split_tunnel_relay_and_invalid() {
        // Distributed accounts are invisible in the assignment maps;
        // these counts are what the chain-clash warning reads.
        let counts = account_proxy_url_counts([
            (true, Some("http://user:pw@exit.example:8080")),
            (true, Some("socks5h://exit.example:1080")),
            (true, Some("cfworker://relay.example.workers.dev")),
            (true, Some("ftp://not-a-proxy.example")),
            (true, None),
            (true, Some("  ")),
            // Disabled accounts do not dial, so they cannot clash.
            (false, Some("http://exit.example:8080")),
        ]);
        assert_eq!(counts["tunnel"], 2);
        assert_eq!(counts["relay"], 1);
        assert_eq!(counts["invalid"], 1);
        assert_eq!(counts["total"], 4);
    }

    #[tokio::test]
    async fn a_hanging_proxy_fails_at_the_probe_ceiling_not_the_dispatch_one() {
        // Accepts TCP, then never answers: the classic dead exit that
        // used to hold each of five sequential hits for the full cap.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for stream in listener.incoming().take(2) {
                if let Ok(stream) = stream {
                    held.push(stream);
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
            drop(held);
        });
        let (_dir, store) = temp_store();
        store
            .upsert(record(
                "proxy-hangs",
                ProxyKind::Http,
                &format!("http://127.0.0.1:{port}"),
            ))
            .unwrap();
        let started = std::time::Instant::now();
        let outcome = store
            .probe("proxy-hangs", "http://probe.invalid/health", 30_000, 600_000)
            .await
            .unwrap();
        assert!(!outcome.ok);
        assert_eq!(outcome.state, "failed");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "hanging proxy took {:?}, ceiling is {PROBE_TIMEOUT_MS}ms",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn probe_clients_do_not_poison_the_dispatch_cache_and_relay_probes_fail_closed() {
        let (_dir, store) = temp_store();
        store
            .upsert(record("proxy-p", ProxyKind::Http, "http://127.0.0.1:3128"))
            .unwrap();
        let plan = crate::upstream::egress::EgressPlan::resolve_parts(
            &store,
            "openai",
            Some("http://127.0.0.1:3128"),
        )
        .unwrap();
        store.client_for(&plan, 30_000, 600_000).unwrap();
        store.client_for(&plan, PROBE_TIMEOUT_MS, PROBE_TIMEOUT_MS).unwrap();
        assert_eq!(
            store.client_count(),
            2,
            "different timeouts are different clients"
        );
        store.client_for(&plan, 30_000, 600_000).unwrap();
        assert_eq!(store.client_count(), 2, "same timeouts reuse the client");

        // A relay probe whose target cannot be rewritten must error, not
        // dial the raw target with the relay token attached.
        let mut relay = record("proxy-relay", ProxyKind::CfRelay, "https://relay.example");
        relay.relay_token = Some("relay-s3cret".to_string());
        store.upsert(relay).unwrap();
        let err = store
            .probe("proxy-relay", "not a url", PROBE_TIMEOUT_MS, PROBE_TIMEOUT_MS)
            .await
            .unwrap_err();
        assert!(!err.contains("relay-s3cret"), "{err}");
    }


    #[test]
    fn salvaged_proxies_survive_restart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(PROXY_STORE_FILE),
            r#"{"proxies":[{"id":"good","name":"g","kind":"http","url":"http://127.0.0.1:8080","enabled":true},{"id":"bad","kind":"http","url":7},{"id":"good","name":"dupe","kind":"http","url":"http://127.0.0.1:8081","enabled":true}],"provider_proxies":{"openai":"good"}}"#,
        )
        .unwrap();
        let store = ProxyStore::new(dir.path());
        assert_eq!(store.all_unmasked().len(), 1);
        drop(store);
        let restarted = ProxyStore::new(dir.path());
        assert_eq!(restarted.all_unmasked().len(), 1);
        assert_eq!(restarted.all_unmasked()[0].id, "good");
    }

    #[test]
    fn a_corrupt_store_is_quarantined_not_overwritten() {
        for corrupt in ["{not json canary-corrupt", "", "[]", "{\"proxies\":{}}"] {
            let dir = tempfile::tempdir().unwrap();
            std::fs::write(dir.path().join(PROXY_STORE_FILE), corrupt).unwrap();
            let store = ProxyStore::new(dir.path());
            assert!(store.load_error().is_some(), "corrupt {corrupt:?} must surface");
            assert!(store.all_unmasked().is_empty());
            store
                .upsert(record("proxy-new", ProxyKind::Http, "http://127.0.0.1:3128"))
                .unwrap();
            let quarantined: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
                .collect();
            assert_eq!(quarantined.len(), 1, "original must be quarantined");
            assert_eq!(
                std::fs::read_to_string(quarantined[0].path()).unwrap(),
                corrupt,
                "quarantine must preserve the original bytes"
            );
            assert_eq!(ProxyStore::new(dir.path()).all_unmasked().len(), 1);
        }
    }

    #[test]
    fn an_unreadable_store_blocks_writes_instead_of_being_replaced() {
        let dir = tempfile::tempdir().unwrap();
        // A directory where the file belongs: present but unreadable, and
        // not something quarantine may move aside.
        std::fs::create_dir(dir.path().join(PROXY_STORE_FILE)).unwrap();
        let store = ProxyStore::new(dir.path());
        assert!(store.load_error().is_some());
        assert!(store
            .upsert(record("proxy-new", ProxyKind::Http, "http://127.0.0.1:3128"))
            .is_err());
        assert!(store.set_provider_proxy("openai", None).is_err());
        assert!(store.set_upstream(UpstreamChain::default()).is_err());
        assert!(dir.path().join(PROXY_STORE_FILE).is_dir(), "original untouched");
    }

    #[test]
    fn a_missing_store_is_a_clean_first_run() {
        let (_dir, store) = temp_store();
        assert!(store.load_error().is_none());
        store
            .upsert(record("proxy-a", ProxyKind::Http, "http://127.0.0.1:3128"))
            .unwrap();
    }

    #[test]
    fn persist_preserves_unknown_fields_instead_of_dropping_them() {
        // Unknown/future fields at every level: a mutation must
        // refuse and leave the file byte-identical, like the
        // sibling stores, not silently drop them in a typed rewrite.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PROXY_STORE_FILE);
        let stored = r#"{"proxies":[{"id":"good","name":"g","kind":"http","url":"http://127.0.0.1:8080","enabled":true,"future_proxy_field":1}],"provider_proxies":{},"upstream":{"enabled":false,"future_upstream_field":2},"proxies_enabled":true,"probe_meta":{"good":{"last_probe_ms":1,"state":"ok","future_meta_field":3}},"future_top_field":4}"#;
        std::fs::write(&path, stored).unwrap();
        let store = ProxyStore::new(dir.path());
        assert_eq!(store.all_unmasked().len(), 1);
        let err = store.set_proxies_enabled(false).unwrap_err();
        for label in [
            "future_top_field",
            "proxies[].future_proxy_field",
            "upstream.future_upstream_field",
            "probe_meta[].future_meta_field",
        ] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
    }

    #[test]
    fn persistence_failure_is_reported_and_memory_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let store = ProxyStore::new(&blocker);
        assert!(store.load_error().is_some());
        let err = store
            .upsert(record("proxy-a", ProxyKind::Http, "http://127.0.0.1:3128"))
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(store.all_unmasked().is_empty());
    }

    /// Account pins key into the plan client cache, so churning pin URLs
    /// must not grow it without bound; the same plan reuses one client.
    #[test]
    fn the_plan_client_cache_is_bounded_and_reused() {
        let (_dir, store) = temp_store();
        for port in 0..300u32 {
            let url = format!("http://127.0.0.1:{}", 20_000 + port);
            let plan = crate::upstream::egress::EgressPlan::resolve_parts(
                &store,
                "codex",
                Some(&url),
            )
            .unwrap();
            store.client_for(&plan, 1_000, 5_000).unwrap();
            store.client_for(&plan, 1_000, 5_000).unwrap();
        }
        assert!(
            store.client_count() <= 256,
            "cache must stay bounded, got {}",
            store.client_count()
        );
    }

    #[tokio::test]
    async fn admin_key_cannot_create_or_retarget_internal_pool_proxy() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = axum::http::HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let create = |headers: axum::http::HeaderMap, body: serde_json::Value| {
            let state = state.clone();
            async move {
                proxies_create(
                    State(state),
                    headers,
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
                .status()
            }
        };
        // Admin creating an internal pool proxy: 403, nothing stored.
        let internal = serde_json::json!({
            "id": "proxy-in", "name": "in", "kind": "http",
            "url": "http://127.0.0.1:3128",
        });
        assert_eq!(
            create(admin_headers.clone(), internal.clone()).await,
            axum::http::StatusCode::FORBIDDEN
        );
        assert!(state.proxies.get("proxy-in").is_none());
        // Operator creates it; admin re-posting it unchanged passes,
        // admin retargeting it at another internal host is refused.
        assert_eq!(
            create(op_headers.clone(), internal.clone()).await,
            axum::http::StatusCode::CREATED
        );
        assert_eq!(
            create(admin_headers.clone(), internal).await,
            axum::http::StatusCode::CREATED
        );
        let patch = |headers: axum::http::HeaderMap, body: serde_json::Value| {
            let state = state.clone();
            async move {
                proxies_patch(
                    State(state),
                    headers,
                    Path("proxy-in".to_string()),
                    axum::body::Bytes::from(body.to_string()),
                )
                .await
                .status()
            }
        };
        assert_eq!(
            patch(
                admin_headers.clone(),
                serde_json::json!({"name": "renamed"}),
            )
            .await,
            axum::http::StatusCode::OK,
            "unchanged internal dial edited by admin passes"
        );
        assert_eq!(
            patch(
                admin_headers.clone(),
                serde_json::json!({"url": "http://169.254.169.254:3128"}),
            )
            .await,
            axum::http::StatusCode::FORBIDDEN
        );
        assert_eq!(
            state.proxies.get("proxy-in").unwrap().url,
            "http://127.0.0.1:3128",
            "refused retarget must not persist"
        );
        assert_eq!(
            patch(
                op_headers.clone(),
                serde_json::json!({"url": "http://169.254.169.254:3128"}),
            )
            .await,
            axum::http::StatusCode::OK
        );
        // Enabling a disabled assigned proxy via create/upsert is a
        // reroute of the internal connection, same as PATCH.
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "conn-local".into(),
                provider: "ollama".into(),
                name: "local".into(),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        let assigned = serde_json::json!({
            "id": "proxy-assigned", "name": "assigned", "kind": "http",
            "url": "http://proxy.example.com:3128", "enabled": false,
        });
        assert_eq!(
            create(op_headers.clone(), assigned.clone()).await,
            axum::http::StatusCode::CREATED
        );
        state
            .proxies
            .set_provider_proxy("ollama", Some("proxy-assigned"))
            .unwrap();
        let mut enabling = assigned.clone();
        enabling["enabled"] = serde_json::json!(true);
        assert_eq!(
            create(admin_headers.clone(), enabling.clone()).await,
            axum::http::StatusCode::FORBIDDEN
        );
        assert!(!state.proxies.get("proxy-assigned").unwrap().enabled);
        assert_eq!(
            create(op_headers.clone(), enabling).await,
            axum::http::StatusCode::CREATED
        );
        // Disabling it again is also an internal reroute for admin.
        assert_eq!(
            create(admin_headers.clone(), assigned).await,
            axum::http::StatusCode::FORBIDDEN
        );
        assert!(state.proxies.get("proxy-assigned").unwrap().enabled);
        // Eli internal-proxy family: PATCH enable/disable, master
        // toggle, and DELETE of an internal pool record are
        // operator-tier even when it serves only public connections
        // (proxy-in is assigned nowhere; conn-local is ollama but
        // proxy-in does not serve it).
        assert_eq!(
            patch(admin_headers.clone(), serde_json::json!({"enabled": false})).await,
            axum::http::StatusCode::FORBIDDEN,
            "admin disabling internal pool proxy"
        );
        assert_eq!(
            patch(op_headers.clone(), serde_json::json!({"enabled": false})).await,
            axum::http::StatusCode::OK
        );
        assert_eq!(
            patch(admin_headers.clone(), serde_json::json!({"enabled": true})).await,
            axum::http::StatusCode::FORBIDDEN,
            "admin enabling internal pool proxy via PATCH"
        );
        assert!(!state.proxies.get("proxy-in").unwrap().enabled);
        assert_eq!(
            patch(op_headers.clone(), serde_json::json!({"enabled": true})).await,
            axum::http::StatusCode::OK
        );
        let master = |headers: axum::http::HeaderMap, enabled: bool| {
            let state = state.clone();
            async move {
                proxies_enabled_put(
                    State(state),
                    headers,
                    axum::body::Bytes::from(
                        serde_json::json!({"enabled": enabled}).to_string(),
                    ),
                )
                .await
                .status()
            }
        };
        assert_eq!(
            master(admin_headers.clone(), false).await,
            axum::http::StatusCode::FORBIDDEN,
            "admin master-off with internal pool enabled"
        );
        assert_eq!(master(op_headers.clone(), false).await, axum::http::StatusCode::OK);
        assert_eq!(
            master(admin_headers.clone(), true).await,
            axum::http::StatusCode::FORBIDDEN,
            "admin master-on arms internal pool proxy"
        );
        assert_eq!(master(op_headers.clone(), true).await, axum::http::StatusCode::OK);
        assert_eq!(
            proxies_delete(
                State(state.clone()),
                admin_headers.clone(),
                Path("proxy-in".to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN,
            "admin deleting internal pool proxy"
        );
        assert!(state.proxies.get("proxy-in").is_some());
        // Account pin pre-arm: assigning to a nonexistent connection
        // is refused; clearing a dangling pin is allowed.
        assert_eq!(
            account_proxy_put(
                State(state.clone()),
                op_headers.clone(),
                Path("conn-ghost".to_string()),
                axum::body::Bytes::from(
                    serde_json::json!({"proxy_id": "proxy-in"}).to_string(),
                ),
            )
            .await
            .status(),
            axum::http::StatusCode::NOT_FOUND
        );
        assert!(state.proxies.account_proxy("conn-ghost").is_none());
        assert_eq!(
            proxies_delete(
                State(state.clone()),
                op_headers.clone(),
                Path("proxy-in".to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        // A public pool proxy stays admin-creatable.
        assert_eq!(
            create(
                admin_headers,
                serde_json::json!({
                    "id": "proxy-pub", "name": "pub", "kind": "http",
                    "url": "http://proxy.example.com:3128",
                }),
            )
            .await,
            axum::http::StatusCode::CREATED
        );
    }

    #[tokio::test]
    async fn admin_key_cannot_test_pool_proxy_serving_designated() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        state
            .proxies
            .upsert(record(
                "proxy-des",
                ProxyKind::Http,
                "http://proxy.example.com:3128",
            ))
            .unwrap();
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-des".into(),
                provider: "opencode".into(),
                name: "c-des".into(),
                enabled: true,
                free_lane_account: true,
                ..Default::default()
            })
            .unwrap();
        state
            .proxies
            .set_account_proxy("c-des", Some("proxy-des"))
            .unwrap();
        // Admin testing the designated account's egress: refused
        // before any dial, even to a public probe URL.
        let response = proxies_test(
            State(state.clone()),
            admin_headers,
            Path("proxy-des".to_string()),
            axum::body::Bytes::from(
                serde_json::json!({"url": "https://example.com/"}).to_string(),
            ),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn admin_key_cannot_test_unassigned_twin_of_designated_or_settings_egress() {
        // Identity is the normalized dial, not the exact string: a
        // designated direct pin without trailing slash, and the
        // settings egress fallback, both judge identical to an
        // unassigned twin record spelling the same exit differently.
        assert!(same_proxy_identity(
            "http://user:pass@proxy.example.com:3128",
            "http://user:pass@PROXY.example.com:3128/"
        ));
        assert!(same_proxy_identity(
            "http://user:p%40ss@proxy.example.com",
            "http://user:p@ss@proxy.example.com:80/"
        ));
        assert!(same_proxy_identity(
            "socks5h://user:pass@proxy.example.com:1080",
            "socks5://user:pass@proxy.example.com:1080/"
        ));
        assert!(!same_proxy_identity(
            "http://user:pass@proxy.example.com:3128",
            "http://user:other@proxy.example.com:3128/"
        ));
        // Scheme and tunnel path are not identity on the wire.
        assert!(same_proxy_identity(
            "http://user:pass@proxy.example.com:3128",
            "socks5://user:pass@proxy.example.com:3128/anything?x=1"
        ));
        assert!(same_proxy_identity(
            "http://user@proxy.example.com:3128",
            "http://user:@proxy.example.com:3128/"
        ));
        // IPv6 forms embedding the IPv4 endpoint dial the same
        // exit as the bare IPv4 twin.
        for spelling in [
            "http://user:pass@[::ffff:203.0.113.1]:3128",
            "http://user:pass@[0:0:0:0:0:ffff:cb00:7101]:3128/",
            "socks5://user:pass@[::203.0.113.1]:3128",
            "http://user:pass@[::ffff:0:203.0.113.1]:3128",
            "http://user:pass@[64:ff9b::203.0.113.1]:3128",
            "http://user:pass@[64:ff9b:1:cb00:71:100::]:3128",
            "http://user:pass@[fe80::1%25eth0]:3128",
        ] {
            let twin = if spelling.contains("fe80") {
                "http://user:pass@[fe80:0:0:0:0:0:0:1]:3128/"
            } else {
                "http://user:pass@203.0.113.1:3128/"
            };
            assert!(
                same_proxy_identity(spelling, twin),
                "{spelling} must judge identical to {twin}"
            );
        }
        assert!(!same_proxy_identity(
            "http://user:pass@[::ffff:203.0.113.2]:3128",
            "http://user:pass@203.0.113.1:3128/"
        ));
        assert!(same_proxy_identity(
            "socks5://user:pass@proxy.example.com%2e:3128",
            "http://user:pass@proxy.example.com:3128/"
        ));
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-des".into(),
                provider: "opencode".into(),
                name: "c-des".into(),
                enabled: true,
                free_lane_account: true,
                proxy_url: Some("http://user:pass@proxy.example.com:3128".into()),
                ..Default::default()
            })
            .unwrap();
        {
            let mut settings = state.settings.write().unwrap();
            settings.proxy_defaults.egress_proxy_url =
                Some("http://egress:secret@egress.example.com:8080".into());
            settings.mark_group_live("proxy_defaults");
        }
        // Twin of the designated pin: structured credentials, no
        // assignment anywhere.
        let mut twin = record("proxy-twin", ProxyKind::Http, "http://proxy.example.com:3128");
        twin.username = Some("user".into());
        twin.password = Some("pass".into());
        state.proxies.upsert(twin).unwrap();
        // Twin of the settings egress identity.
        state
            .proxies
            .upsert(record(
                "proxy-egress-twin",
                ProxyKind::Http,
                "http://egress:secret@egress.example.com:8080/",
            ))
            .unwrap();
        // Designated pin spelled IPv4-mapped IPv6; twin record
        // spells the same exit as bare IPv4.
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-des-ip".into(),
                provider: "opencode".into(),
                name: "c-des-ip".into(),
                enabled: true,
                free_lane_account: true,
                proxy_url: Some("http://user:pass@[::ffff:203.0.113.1]:3128".into()),
                ..Default::default()
            })
            .unwrap();
        state
            .proxies
            .upsert(record(
                "proxy-ip-twin",
                ProxyKind::Http,
                "http://user:pass@203.0.113.1:3128/",
            ))
            .unwrap();
        for id in ["proxy-twin", "proxy-egress-twin", "proxy-ip-twin"] {
            let response = proxies_test(
                State(state.clone()),
                admin_headers.clone(),
                Path(id.to_string()),
                axum::body::Bytes::from(
                    serde_json::json!({"url": "https://example.com/"}).to_string(),
                ),
            )
            .await;
            assert_eq!(
                response.status(),
                axum::http::StatusCode::FORBIDDEN,
                "admin test of {id} must be refused before any dial"
            );
        }
        // Twin of a record assigned to the designated row: the
        // serving record's dial is a protected identity too.
        state
            .proxies
            .upsert(record(
                "proxy-serving",
                ProxyKind::Http,
                "http://svc:secret@svc.example.com:3128",
            ))
            .unwrap();
        state
            .proxies
            .set_account_proxy("c-des", Some("proxy-serving"))
            .unwrap();
        state
            .proxies
            .upsert(record(
                "proxy-serving-twin",
                ProxyKind::Socks5,
                "socks5://svc:secret@svc.example.com:3128/path",
            ))
            .unwrap();
        let response = proxies_test(
            State(state.clone()),
            admin_headers.clone(),
            Path("proxy-serving-twin".to_string()),
            axum::body::Bytes::from(
                serde_json::json!({"url": "https://example.com/"}).to_string(),
            ),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
        // Copying the twin onto the admin's own connection is the
        // same spend through a different door.
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "c-own".into(),
                provider: "openai".into(),
                name: "c-own".into(),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        for id in ["proxy-serving-twin", "proxy-ip-twin"] {
            let response = account_proxy_put(
                State(state.clone()),
                admin_headers.clone(),
                Path("c-own".to_string()),
                axum::body::Bytes::from(
                    serde_json::json!({"proxy_id": id}).to_string(),
                ),
            )
            .await;
            assert_eq!(
                response.status(),
                axum::http::StatusCode::FORBIDDEN,
                "admin assign of {id} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn admin_key_cannot_arm_internal_pool_proxy_serving_only_public() {
        // No internal connection anywhere: the reroute gate sees
        // nothing, so these verdicts isolate the pool-record gates.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = axum::http::HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "conn-pub".into(),
                provider: "openai".into(),
                name: "pub".into(),
                base_url: Some("https://api.openai.com/v1".into()),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        // Operator stores a disabled internal pool proxy and assigns
        // it to the public provider.
        assert_eq!(
            proxies_create(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(
                    serde_json::json!({
                        "id": "proxy-in", "name": "in", "kind": "http",
                        "url": "http://127.0.0.1:3128", "enabled": false,
                    })
                    .to_string(),
                ),
            )
            .await
            .status(),
            axum::http::StatusCode::CREATED
        );
        state
            .proxies
            .set_provider_proxy("openai", Some("proxy-in"))
            .unwrap();
        // PATCH enabling: admin 403, still disabled; operator OK.
        assert_eq!(
            proxies_patch(
                State(state.clone()),
                admin_headers.clone(),
                Path("proxy-in".to_string()),
                axum::body::Bytes::from(serde_json::json!({"enabled": true}).to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        assert!(!state.proxies.get("proxy-in").unwrap().enabled);
        assert_eq!(
            proxies_patch(
                State(state.clone()),
                op_headers.clone(),
                Path("proxy-in".to_string()),
                axum::body::Bytes::from(serde_json::json!({"enabled": true}).to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        // Master toggle either way: admin 403 while internal enabled.
        for enabled in [false, true] {
            assert_eq!(
                proxies_enabled_put(
                    State(state.clone()),
                    admin_headers.clone(),
                    axum::body::Bytes::from(
                        serde_json::json!({"enabled": enabled}).to_string(),
                    ),
                )
                .await
                .status(),
                // false is a real toggle; true is a no-op round-trip.
                if enabled {
                    axum::http::StatusCode::OK
                } else {
                    axum::http::StatusCode::FORBIDDEN
                }
            );
        }
        assert!(state.proxies.proxies_enabled());
        assert_eq!(
            proxies_enabled_put(
                State(state.clone()),
                op_headers.clone(),
                axum::body::Bytes::from(serde_json::json!({"enabled": false}).to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
        assert_eq!(
            proxies_enabled_put(
                State(state.clone()),
                admin_headers.clone(),
                axum::body::Bytes::from(serde_json::json!({"enabled": true}).to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN,
            "admin master-on arms the internal pool proxy"
        );
        assert!(!state.proxies.proxies_enabled());
        // Retarget-away from internal: admin 403 even unassigned
        // shape (here assigned, enabled unchanged).
        assert_eq!(
            proxies_patch(
                State(state.clone()),
                admin_headers.clone(),
                Path("proxy-in".to_string()),
                axum::body::Bytes::from(
                    serde_json::json!({"url": "http://proxy.example.com:3128"}).to_string(),
                ),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        assert_eq!(state.proxies.get("proxy-in").unwrap().url, "http://127.0.0.1:3128");
        // DELETE: admin 403, operator OK.
        assert_eq!(
            proxies_delete(
                State(state.clone()),
                admin_headers.clone(),
                Path("proxy-in".to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::FORBIDDEN
        );
        assert_eq!(
            proxies_delete(
                State(state.clone()),
                op_headers.clone(),
                Path("proxy-in".to_string()),
            )
            .await
            .status(),
            axum::http::StatusCode::OK
        );
    }

    #[tokio::test]
    async fn admin_key_cannot_arm_padded_internal_or_protected_upstream_chain() {
        // The store trims an enabled chain id before writing, so the
        // handler must judge the trimmed identity: a padded id must
        // not slip the pool/protected gates and then arm the real
        // record. Public connection only, no designated row, so the
        // reroute gates see nothing and these verdicts isolate the
        // assignment gates.
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = axum::http::HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        state
            .provider_connections
            .upsert(crate::server::providers_admin::ProviderConnection {
                id: "conn-pub".into(),
                provider: "openai".into(),
                name: "pub".into(),
                base_url: Some("https://api.openai.com/v1".into()),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        state
            .proxies
            .upsert(record("proxy-in", ProxyKind::Http, "http://127.0.0.1:3128"))
            .unwrap();
        // Protected identity with no designated row: a twin of the
        // operator's settings egress fallback.
        {
            let mut settings = state.settings.write().unwrap();
            settings.proxy_defaults.egress_proxy_url =
                Some("http://egress:secret@egress.example.com:8080".into());
            settings.mark_group_live("proxy_defaults");
        }
        state
            .proxies
            .upsert(record(
                "proxy-egress-twin",
                ProxyKind::Http,
                "http://egress:secret@egress.example.com:8080/",
            ))
            .unwrap();
        state
            .proxies
            .upsert(record(
                "proxy-pub",
                ProxyKind::Http,
                "http://proxy.example.com:3128",
            ))
            .unwrap();
        let put = |headers: axum::http::HeaderMap, enabled: bool, proxy_id: &str| {
            let state = state.clone();
            let proxy_id = proxy_id.to_string();
            async move {
                upstream_put(
                    State(state),
                    headers,
                    axum::body::Bytes::from(
                        serde_json::json!({"enabled": enabled, "proxy_id": proxy_id})
                            .to_string(),
                    ),
                )
                .await
                .status()
            }
        };
        for padded in [" proxy-in ", "\tproxy-in\n", " proxy-egress-twin "] {
            assert_eq!(
                put(admin_headers.clone(), true, padded).await,
                axum::http::StatusCode::FORBIDDEN,
                "admin arming padded {padded:?} must be refused"
            );
            let chain = state.proxies.upstream();
            assert!(!chain.enabled, "refused chain must stay disabled");
            assert_eq!(chain.proxy_id, None, "refused chain must stay unset");
        }
        // Whitespace-only enabled id is no id at all.
        assert_eq!(
            put(admin_headers.clone(), true, "   ").await,
            axum::http::StatusCode::BAD_REQUEST
        );
        assert_eq!(state.proxies.upstream().proxy_id, None);
        // Disabled branch stores the trimmed id, never the padding;
        // whitespace-only stores nothing.
        assert_eq!(
            put(admin_headers.clone(), false, " proxy-pub ").await,
            axum::http::StatusCode::OK
        );
        let chain = state.proxies.upstream();
        assert!(!chain.enabled);
        assert_eq!(chain.proxy_id.as_deref(), Some("proxy-pub"));
        let stored = state
            .proxies
            .set_upstream(UpstreamChain {
                enabled: false,
                proxy_id: Some("  proxy-in  ".to_string()),
            })
            .unwrap();
        assert_eq!(stored.proxy_id.as_deref(), Some("proxy-in"));
        let stored = state
            .proxies
            .set_upstream(UpstreamChain {
                enabled: false,
                proxy_id: Some("   ".to_string()),
            })
            .unwrap();
        assert_eq!(stored.proxy_id, None);
        // Operator arming a padded id stores the trimmed identity,
        // and an admin re-putting that same padded id is the
        // unchanged assignment, not a change away from it.
        assert_eq!(
            put(op_headers.clone(), true, " proxy-in ").await,
            axum::http::StatusCode::OK
        );
        assert_eq!(
            state.proxies.upstream().proxy_id.as_deref(),
            Some("proxy-in")
        );
        assert_eq!(
            put(admin_headers.clone(), true, " proxy-in ").await,
            axum::http::StatusCode::OK,
            "unchanged padded assignment stays allowed"
        );
        assert!(state.proxies.upstream().enabled);
        assert_eq!(
            state.proxies.upstream().proxy_id.as_deref(),
            Some("proxy-in")
        );
    }
}
