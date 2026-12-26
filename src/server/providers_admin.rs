//! Provider connection management (parity: the original `/api/providers`
//! CRUD + provider nodes — api-key connections persisted in
//! `$DATA_DIR/provider-connections.json` and registered into the live
//! registry at runtime).
//!
//! Beyond the connection row itself this module owns three things the
//! dashboard surface needs:
//!
//! * [`ConnectionExtras`] — arbitrary per-account HTTP headers + a per-account
//!   request timeout, stored in their own 0600 sidecar
//!   (`provider-connection-extras.json`) keyed by connection id. They live
//!   apart from the row so the row's schema stays stable for every other
//!   consumer in the tree, and so the secret-bearing header values never end up
//!   in a file that gets copied around whole.
//! * [`validate_base_url`] — the SSRF guard every base URL this gateway dials
//!   must pass, plus [`validate_proxy_url_of`] / [`egress_for`] so the
//!   per-account proxy is validated on the way in and usable on the way out.
//! * [`ConnectionTestVerdict`] + [`provider_connection_probe`] — the structured
//!   reachability / key / chat verdict for one connection.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ProviderConnection {
    /// Subscription OAuth credentials (34a3830). Default = no OAuth.
    #[serde(default)]
    pub oauth: crate::oauth::OAuthCredentials,
    #[serde(default)]
    pub id: String,
    /// provider: registry id (anthropic/openai/...), a short custom
    /// slug (`ew`, with `custom_kind` declaring its protocol), or a
    /// legacy compatible family id (`openai-compatible-<name>` /
    /// `anthropic-compatible-<name>`, kept as a migration alias).
    pub provider: String,
    /// Custom-provider protocol (`openai` | `anthropic` | `cc`) for
    /// short-slug provider ids. `None` for catalogue providers and for
    /// legacy family ids, whose kind the id itself encodes.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "customKind")]
    pub custom_kind: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "apiKey")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "baseUrl")]
    pub base_url: Option<String>,
    /// Per-connection SSRF opt-in: may `base_url` point at an
    /// internal/loopback/LAN host (local Ollama/vLLM)? Only explicit
    /// `Some(true)` allows it; `None` (legacy/imported) is PublicOnly.
    /// Legacy internal records are disabled at load until the operator
    /// opts in explicitly; `allow_internal_inferred` marks that state.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "allowInternal")]
    pub allow_internal: Option<bool>,
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "allowInternalInferred"
    )]
    pub allow_internal_inferred: bool,
    /// Separate opt-in for an internal OAuth token URL. Base-URL
    /// allow-internal never extends to the credential-bearing token
    /// endpoint.
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "allowInternalTokenUrl"
    )]
    pub allow_internal_token_url: bool,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "apiType")]
    pub api_type: Option<String>,
    /// `_omnirouteForceResponsesUpstream` parity (`providerSpecificData`).
    /// Serialized under the upstream name so a hand-edited connection file
    /// round-trips unchanged.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        alias = "_omnirouteForceResponsesUpstream"
    )]
    pub force_responses_upstream: Option<bool>,
    /// Optional custom chat path (`providerSpecificData.chatPath` parity).
    /// Sanitized on registration (`crate::registry::sanitize_path`): an
    /// invalid value falls back to the apiType-derived default path instead of
    /// erroring, and the `custom-json` family stores `""` to keep the base
    /// URL verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "chatPath")]
    pub chat_path: Option<String>,
    /// Explicit search executor tag (`tavily` | `exa` | `brave` |
    /// `serper`): this connection serves `/v1/search` through the
    /// normalized search layer even when its provider id / base URL do
    /// not name a known search API. `None` = infer from provider id /
    /// base URL host, else not a search connection.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "searchProvider")]
    pub search_provider: Option<String>,
    /// Upstream account id for providers whose quota/analytics API is
    /// account-scoped (Cloudflare Workers AI). Not a secret; the token
    /// stays in `api_key`. Falls back to parsing `/accounts/{id}/` out
    /// of `base_url` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "accountId")]
    pub account_id: Option<String>,
    /// Optional outbound proxy for this connection's upstream traffic
    /// (`http://`, `socks5://` or `socks5h://`; see
    /// `crate::upstream::egress::Egress`). This is the "one proxy per account"
    /// rule: the egress applies only to requests that use this account, so it
    /// moves that credential onto the exit's upstream quota bucket and pins
    /// this account's exit IP — an account that must leave from a specific IP
    /// gets exactly one proxy URL and every request on it tunnels through.
    /// Values survive every store rewrite because they round-trip through this
    /// struct, and the password is masked wherever the connection is rendered.
    ///
    /// Validate with [`validate_proxy_url_of`] before storing, and read the
    /// dial through [`egress_for`] — that is the accessor the egress layer
    /// should use.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "proxyUrl")]
    pub proxy_url: Option<String>,
    /// `requiresPlainStringContent` parity: this connection's compatible facade
    /// only accepts plain-string message content (see
    /// `crate::registry::RegistryEntry::requires_plain_string_content`).
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "requiresPlainStringContent"
    )]
    pub requires_plain_string_content: bool,
    #[serde(default, alias = "models")]
    pub model_list: Vec<String>,
    /// models discovered from the upstream `/models` listing (see sync-models)
    #[serde(default)]
    pub synced_models: Vec<String>,
    /// Capability metadata discovered alongside `synced_models`.
    #[serde(default)]
    pub model_metadata: std::collections::HashMap<String, crate::registry::ModelMetadata>,
    /// epoch ms of the last successful sync (0 = never)
    #[serde(default)]
    pub synced_at_ms: u128,
    /// models hidden from `/v1/models`, the catalog and routing candidates
    #[serde(default)]
    pub hidden_models: Vec<String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Operator-set priority within the provider (1 = preferred), stamped
    /// only by `POST /v1/provider-connections/reorder`. `None` = never
    /// reordered: file order applies and selection gives no priority bonus,
    /// so an untouched pool behaves exactly as before this field existed.
    /// Priority is a preference, not strict failover — hard filters
    /// (cooling/quota/dead auth) and cache affinity still win; see
    /// `router::selection::priority_bonus`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    #[serde(default)]
    pub created_at_ms: u128,
    /// Operator designation: this account is a *free* account that may
    /// be used on the OpenCode free lane (client-shaped requests).
    /// Default false — a paid key must never be sent through the free
    /// lane's impersonation shape, and the gateway cannot tell a free
    /// Zen account from a paid one by looking at the key, so the
    /// operator marks the free ones. Only honoured for the free-lane
    /// providers (`opencode` / `opencode-zen`).
    #[serde(
        default,
        skip_serializing_if = "std::ops::Not::not",
        alias = "freeLaneAccount"
    )]
    pub free_lane_account: bool,
}

impl ProviderConnection {
    pub fn allow_internal_effective(&self) -> bool {
        self.allow_internal == Some(true)
    }
    pub fn ssrf_policy(&self) -> SsrfPolicy {
        if self.allow_internal_effective() {
            SsrfPolicy::AllowInternal
        } else {
            SsrfPolicy::PublicOnly
        }
    }
    pub fn token_ssrf_policy(&self) -> SsrfPolicy {
        if self.allow_internal_token_url {
            SsrfPolicy::AllowInternal
        } else {
            SsrfPolicy::PublicOnly
        }
    }
}

impl std::fmt::Debug for ProviderConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderConnection")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("name", &self.name)
            .field("has_api_key", &self.api_key.is_some())
            .field("oauth", &self.oauth)
            .field("base_url", &self.base_url)
            .field(
                "proxy_url",
                &self
                    .proxy_url
                    .as_deref()
                    .map(crate::upstream::egress::mask_proxy_url),
            )
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

fn default_enabled() -> bool {
    true
}

// ── custom headers ──────────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionHeader {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

impl std::fmt::Debug for ConnectionHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionHeader")
            .field("name", &self.name)
            .field("has_value", &!self.value.is_empty())
            .finish_non_exhaustive()
    }
}

/// Reject a header *name* that could break out of the HTTP header block.
///
/// A name is only usable if it is a legal field name: no colon (would terminate
/// the field early), no whitespace (an injected header), and above all no
/// CR/LF — a name that carries them smuggles a whole extra header line past the
/// upstream (request smuggling / response splitting). UTF-8 is allowed so a
/// gateway with a non-ASCII custom header still works.
pub fn sanitize_header_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("header name is empty".into());
    }
    if trimmed.len() > 256 {
        return Err("header name too long (max 256 bytes)".into());
    }
    for ch in trimmed.chars() {
        match ch {
            '\r' | '\n' | '\0' => return Err("header name must not contain CR/LF/NUL".into()),
            ':' => return Err("header name must not contain a colon".into()),
            ' ' | '\t' => return Err("header name must not contain whitespace".into()),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                return Err(format!(
                    "header name must not contain control char U+{:04X}",
                    c as u32
                ))
            }
            _ => {}
        }
    }
    Ok(trimmed.to_string())
}

/// The same injection guard applies to values: a value embedding
/// `\r\nX-Evil: 1` smuggles an extra header. Values may be empty (some
/// gateways treat a present-but-blank header as a flag) and may contain
/// spaces / UTF-8.
pub fn sanitize_header_value(value: &str) -> Result<String, String> {
    if value.len() > 8192 {
        return Err("header value too long (max 8192 bytes)".into());
    }
    for ch in value.chars() {
        match ch {
            '\r' | '\n' | '\0' => return Err("header value must not contain CR/LF/NUL".into()),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                return Err(format!(
                    "header value must not contain control char U+{:04X}",
                    c as u32
                ))
            }
            _ => {}
        }
    }
    Ok(value.to_string())
}

/// Validate a whole header list and reject duplicate names (case-insensitive).
/// Returns the normalized list (trimmed names) or the first error, so a caller
/// can refuse a request before it reaches the store.
pub fn sanitize_headers(headers: &[ConnectionHeader]) -> Result<Vec<ConnectionHeader>, String> {
    if headers.len() > 64 {
        return Err("too many custom headers (max 64)".into());
    }
    let mut out: Vec<ConnectionHeader> = Vec::with_capacity(headers.len());
    for h in headers {
        let name = sanitize_header_name(&h.name)?;
        if out.iter().any(|x| x.name.eq_ignore_ascii_case(&name)) {
            return Err(format!("duplicate header name: {name}"));
        }
        let value = sanitize_header_value(&h.value)?;
        out.push(ConnectionHeader { name, value });
    }
    Ok(out)
}

/// Mask a header value like an api key: a short value is unrecoverable, a long
/// one keeps only its first/last characters, and a blank one stays blank.
pub fn mask_header_value(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 8 {
        "••••".to_string()
    } else {
        format!(
            "{}••••{}",
            chars[..4].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}

/// The mask marker every read surface substitutes for a secret value.
pub const MASK_MARKER: &str = "••••";

/// Refuse a header value that still carries the mask marker.
///
/// Reads mask values (`acme••••oken`, or plain `••••` when short), so a
/// client that round-trips a GET into the replace-all PUT would otherwise
/// overwrite the real secret with its own mask — destroying the credential
/// while reporting success. The dashboard already refuses this client-side
/// (Eli PRs #29/#31); this is the server-side guard behind it. A genuine
/// value containing four consecutive bullets is rejected too: it is
/// indistinguishable from a mask, and re-entering it differently is cheap
/// next to silently losing the secret.
pub fn reject_masked_header_values(headers: &[ConnectionHeader]) -> Result<(), String> {
    for h in headers {
        if h.value.contains(MASK_MARKER) {
            return Err(format!(
                "header '{}' value looks masked (contains {MASK_MARKER}); re-enter the real value instead of the masked one",
                h.name.trim()
            ));
        }
    }
    Ok(())
}

/// Header view for a JSON response: names verbatim, values masked.
pub fn mask_headers(headers: &[ConnectionHeader]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|h| (h.name.clone(), mask_header_value(&h.value)))
        .collect()
}

// ── per-connection extras (headers + timeout) ───────────────────────────────

/// Per-account knobs that are not part of the connection row: the arbitrary
/// upstream headers and the request-timeout override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConnectionExtras {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<ConnectionHeader>,
    /// `None` = inherit the global `request_timeout_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Last model a key/message probe proved this account can serve.
    /// Test-key tries it first: a public models listing is not account
    /// access, and a past success is the strongest candidate signal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_model: Option<String>,
}

/// Hand-written like `ModelMetadata`: both spellings of a field in one
/// document (`timeout_ms: null, timeoutMs: 5000`) must not fail the
/// whole extras document as a duplicate field. First non-null wins.
impl<'de> Deserialize<'de> for ConnectionExtras {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = ConnectionExtras;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a connection extras object")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<ConnectionExtras, A::Error> {
                let mut headers: Option<Vec<ConnectionHeader>> = None;
                let mut timeout_ms: Option<u64> = None;
                let mut probe_model: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    macro_rules! take {
                        ($slot:expr) => {
                            if $slot.is_none() {
                                $slot = map.next_value()?;
                            } else {
                                let _ = map.next_value::<serde::de::IgnoredAny>()?;
                            }
                        };
                    }
                    match key.as_str() {
                        "headers" => take!(headers),
                        "timeout_ms" | "timeoutMs" => take!(timeout_ms),
                        "probe_model" | "probeModel" => take!(probe_model),
                        _ => {
                            let _ = map.next_value::<serde::de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(ConnectionExtras {
                    headers: headers.unwrap_or_default(),
                    timeout_ms,
                    probe_model,
                })
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

/// Ceiling for a per-connection request timeout: the same 1h bound
/// settings validation puts on the global `request_timeout_ms`. The
/// override had a floor but no ceiling, so a stored/imported
/// `u64::MAX` became a reqwest timeout that effectively never fires
/// and pinned the account/concurrency slot on a hung upstream.
pub const MAX_CONNECTION_TIMEOUT_MS: u64 = 3_600_000;

impl ConnectionExtras {
    pub fn is_empty(&self) -> bool {
        self.headers.is_empty() && self.timeout_ms.is_none() && self.probe_model.is_none()
    }

    /// Sanitize in place, dropping any header that fails the injection guard.
    /// Called on every write, so a rejected payload never reaches disk. A bad
    /// entry is dropped rather than aborting the whole list — the operator's
    /// other headers survive, and the PUT handler still returns 400 because it
    /// validates before calling this.
    pub fn normalized(mut self) -> Self {
        self.headers = self
            .headers
            .into_iter()
            .filter_map(|h| {
                let name = sanitize_header_name(&h.name).ok()?;
                if sanitize_header_value(&h.value).is_err() {
                    return None;
                }
                Some(ConnectionHeader {
                    name,
                    value: h.value,
                })
            })
            .collect();
        self.timeout_ms = self
            .timeout_ms
            .filter(|t| *t > 0)
            .map(|t| t.min(MAX_CONNECTION_TIMEOUT_MS));
        self.probe_model = self
            .probe_model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());
        self
    }
}

/// Parse the extras out of a request body. Accepts both
/// `{"headers":[...],"timeoutMs":N}` and a bare `[...]` header array, so the
/// dashboard can PATCH just the header list.
pub fn parse_extras(body: &[u8]) -> Result<ConnectionExtras, String> {
    let value: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("invalid body: {e}"))?;
    if value.is_array() {
        let headers: Vec<ConnectionHeader> =
            serde_json::from_value(value).map_err(|e| format!("invalid headers: {e}"))?;
        return Ok(ConnectionExtras {
            headers,
            timeout_ms: None,
        probe_model: None,
        });
    }
    serde_json::from_value(value).map_err(|e| format!("invalid body: {e}"))
}

/// The headers this account contributes on top of the registry-derived ones,
/// already sanitized so a caller cannot forward an injection payload.
pub fn effective_headers(extras: &ConnectionExtras) -> Vec<(String, String)> {
    sanitize_headers(&extras.headers)
        .unwrap_or_default()
        .into_iter()
        .map(|h| (h.name, h.value))
        .collect()
}

/// `None`/0 means "inherit the global ceiling". Anything else is clamped to a
/// 1s floor so a typo like `1` cannot turn every upstream call into an instant
/// failure, and to `MAX_CONNECTION_TIMEOUT_MS` so a legacy/imported value
/// that never passed `normalized` cannot disable the timeout entirely.
pub fn effective_timeout_ms(extras: &ConnectionExtras, global_timeout_ms: u64) -> u64 {
    extras
        .timeout_ms
        .filter(|t| *t > 0)
        .map(|t| t.clamp(1_000, MAX_CONNECTION_TIMEOUT_MS))
        .unwrap_or(global_timeout_ms)
}

/// The egress a connection dials through. This is the accessor the egress pool
/// should read: a direct dial, or one proxy per account.
pub fn egress_for(conn: &ProviderConnection) -> crate::upstream::egress::Egress {
    crate::upstream::egress::Egress::from_proxy_url(conn.proxy_url.as_deref())
}

// ── SSRF guard ──────────────────────────────────────────────────────────────

/// Which host classes a base URL may point at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SsrfPolicy {
    /// Public hosts only (the default). localhost, loopback, link-local,
    /// private ranges, unique-local IPv6, `0.0.0.0`, IPv4-mapped IPv6 and
    /// `::1` are all rejected — a base URL is data an untrusted dashboard user
    /// supplies, so it must not become an internal port scan.
    PublicOnly,
    /// Explicitly allow internal targets. Set only when the operator runs
    /// OmniRoute on a trusted network and genuinely wants to reach
    /// `http://192.168.1.10:8000/v1` (a common local-vLLM setup).
    AllowInternal,
}

/// RFC1918 + loopback + link-local + "this network" + multicast/reserved.
fn is_publicly_routable_ipv4(octets: [u8; 4]) -> bool {
    match octets {
        [0, _, _, _] => false,         // 0.0.0.0/8 ("this network")
        [10, _, _, _] => false,        // RFC1918
        [127, _, _, _] => false,       // loopback
        [169, 254, _, _] => false,     // link-local 169.254/16
        [100, 64..=127, _, _] => false, // CGNAT shared address space
        [172, 16..=31, _, _] => false, // RFC1918
        [192, 0, 0, _] => false,       // IETF protocol assignments
        [192, 0, 2, _] => false,       // TEST-NET-1 documentation
        [192, 168, _, _] => false,     // RFC1918
        [198, 18..=19, _, _] => false, // benchmarking
        [198, 51, 100, _] => false,    // TEST-NET-2 documentation
        [203, 0, 113, _] => false,     // TEST-NET-3 documentation
        [224..=255, _, _, _] => false, // multicast + reserved
        _ => true,
    }
}

/// `true` = the host is allowed under a public-only policy.
pub(crate) fn classify_host(host: &str) -> bool {
    let h = host
        .trim_matches(|c| c == '[' || c == ']')
        .trim_end_matches('.');
    let lower = h.to_ascii_lowercase();
    // IP literals are judged before the name gate below: a public IPv6
    // literal (2606:4700:4700::1111) contains no dot, so the single-label
    // name rule would reject it as an internal name before parsing.
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        return is_publicly_routable_ipv4(ip.octets());
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return false;
        }
        // ::ffff:127.0.0.1 is still loopback: judge the embedded v4 address.
        if let Some(v4) = ip.to_ipv4_mapped() {
            return is_publicly_routable_ipv4(v4.octets());
        }
        let segs = ip.segments();
        if (segs[0] & 0xffc0) == 0xfe80 {
            return false; // link-local fe80::/10
        }
        if (segs[0] & 0xfe00) == 0xfc00 {
            return false; // unique-local fc00::/7
        }
        if segs[0] == 0x2001 && segs[1] == 0x0db8 {
            return false; // documentation 2001:db8::/32
        }
        // Transition embeddings carry an IPv4 address inside: judge it.
        // NAT64 64:ff9b::/96 and 64:ff9b:1::/48, 6to4 2002::/16,
        // Teredo 2001::/32 (server v4 in bits 32..64), IPv4-translated
        // ::ffff:0:0/96.
        let embedded: Option<[u8; 4]> = if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
            Some([(segs[6] >> 8) as u8, segs[6] as u8, (segs[7] >> 8) as u8, segs[7] as u8])
        } else if segs[..3] == [0x0064, 0xff9b, 0x0001] {
            // Local-use /48 embedding splits around the u octet.
            Some([(segs[3] >> 8) as u8, segs[3] as u8, segs[4] as u8, (segs[5] >> 8) as u8])
        } else if segs[0] == 0x2002 {
            Some([(segs[1] >> 8) as u8, segs[1] as u8, (segs[2] >> 8) as u8, segs[2] as u8])
        } else if segs[0] == 0x2001 && segs[1] == 0x0000 {
            Some([(segs[2] >> 8) as u8, segs[2] as u8, (segs[3] >> 8) as u8, segs[3] as u8])
        } else if segs[..4] == [0, 0, 0, 0] && segs[4] == 0xffff && segs[5] == 0 {
            Some([(segs[6] >> 8) as u8, segs[6] as u8, (segs[7] >> 8) as u8, segs[7] as u8])
        } else {
            None
        };
        if let Some(v4) = embedded {
            return is_publicly_routable_ipv4(v4);
        }
        // Only global unicast 2000::/3 is public; everything else
        // (site-local fec0::/10, benchmarking, discard, ...) is not.
        return (segs[0] & 0xe000) == 0x2000;
    }
    // Internal name classes: single-label names resolve through search
    // domains / mDNS / hosts files, never public DNS; the suffix list is
    // the LAN/corporate/metadata spellings resolvers treat as internal.
    if !lower.contains('.')
        || lower == "metadata.google"
        || lower == "metadata.google.internal"
        || [
            ".localhost", ".local", ".localdomain", ".home.arpa", ".lan",
            ".home", ".corp", ".internal", ".intranet", ".private",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        return false;
    }
    // Numeric host spellings are classic SSRF bypasses: a bare integer
    // ("2130706433" == 127.0.0.1), hex ("0x7f000001", "0x7f.1"), and
    // leading-zero octal ("0177.0.0.1") all parse as loopback in some
    // resolvers while looking like names here. Refuse every all-numeric
    // label form rather than guess which resolver wins. A percent-encoded
    // host is the same trick in another alphabet.
    if h.contains('%') {
        return false;
    }
    let labels: Vec<&str> = h.split('.').collect();
    let numeric_label = |label: &str| {
        !label.is_empty()
            && (label.chars().all(|c| c.is_ascii_digit())
                || label
                    .strip_prefix("0x")
                    .or_else(|| label.strip_prefix("0X"))
                    .is_some_and(|hex| {
                        !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit())
                    }))
    };
    if !labels.is_empty() && labels.iter().all(|label| numeric_label(label)) {
        return false;
    }
    true
}

/// Validate a `base_url` before it is stored or used for egress.
///
/// Rules:
/// * scheme must be `http` or `https` (no `file:`, no `data:`, no relative);
/// * no CR/LF/control chars anywhere in the URL (injection / truncation);
/// * the host must not be localhost, loopback, link-local, a private range
///   (RFC1918), unique-local IPv6, multicast, `0.0.0.0`, an IPv4-mapped IPv6
///   address, a bare-integer spelling, or an `*.internal` name;
/// * [`SsrfPolicy::AllowInternal`] lifts that last group only — the scheme and
///   control-char rules still hold.
pub fn validate_base_url(url: &str, policy: SsrfPolicy) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("base_url is empty".into());
    }
    if trimmed.len() > 2048 {
        return Err("base_url too long (max 2048 bytes)".into());
    }
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err("base_url must not contain whitespace".into());
    }
    for ch in trimmed.chars() {
        match ch {
            '\r' | '\n' | '\0' => return Err("base_url must not contain CR/LF/NUL".into()),
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                return Err(format!(
                    "base_url must not contain control char U+{:04X}",
                    c as u32
                ))
            }
            _ => {}
        }
    }
    let parsed =
        reqwest::Url::parse(trimmed).map_err(|e| format!("base_url is not a valid URL: {e}"))?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "base_url scheme must be http or https, got '{scheme}'"
        ));
    }
    // Credentials belong in the connection's key fields, never in the URL:
    // userinfo is a host-confusion spelling ("https://api.example@evil/")
    // and leaks into every log line that prints the base URL. A fragment is
    // never sent upstream; its presence only smuggles a second meaning past
    // string-based checks downstream.
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("base_url must not contain credentials".into());
    }
    if parsed.fragment().is_some() {
        return Err("base_url must not contain a fragment".into());
    }
    let host = parsed
        .host_str()
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "base_url has no host".to_string())?;
    if policy == SsrfPolicy::PublicOnly && !classify_host(host) {
        return Err(format!(
            "base_url host '{host}' is an internal/loopback address; set allow_internal to reach it deliberately"
        ));
    }
    Ok(trimmed.to_string())
}

/// Validate an OAuth token endpoint. Same rules as a base URL, but
/// errors name `tokenUrl`, and the internal-address refusal names
/// `allowInternalTokenUrl` — the separate opt-in that actually governs
/// token URLs — instead of `allow_internal`, which the operator may
/// already have set.
pub fn validate_token_url(url: &str, policy: SsrfPolicy) -> Result<String, String> {
    validate_base_url(url, policy).map_err(|e| {
        let e = e.replace(
            "set allow_internal to reach it deliberately",
            "set allowInternalTokenUrl to reach it deliberately (allowInternal covers the base URL only, never the token endpoint)",
        );
        match e.strip_prefix("base_url") {
            Some(rest) => format!("tokenUrl{rest}"),
            None => e,
        }
    })
}

pub fn url_host_is_internal(url: &str) -> bool {
    reqwest::Url::parse(url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| !classify_host(h)))
        .unwrap_or(false)
}

/// [`validate_base_url`] plus DNS resolution: a public name resolving to
/// a private/loopback address is refused under PublicOnly (the classic
/// rebinding spelling). Resolution failure does not block storing the
/// connection (offline operator), but a resolved private address does.
pub async fn validate_base_url_resolved(
    url: &str,
    policy: SsrfPolicy,
) -> Result<String, String> {
    let valid = validate_base_url(url, policy)?;
    if policy == SsrfPolicy::AllowInternal {
        return Ok(valid);
    }
    let parsed = reqwest::Url::parse(&valid).map_err(|e| e.to_string())?;
    let Some(host) = parsed.host_str() else {
        return Ok(valid);
    };
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(valid); // classify_host already judged the literal
    }
    let port = parsed.port().unwrap_or(if parsed.scheme() == "http" { 80 } else { 443 });
    let lookup = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await;
    if let Ok(Ok(addrs)) = lookup {
        for addr in addrs {
            if !classify_host(&addr.ip().to_string()) {
                return Err(format!(
                    "base_url host '{host}' resolves to internal address {}; set allowInternal to reach it deliberately",
                    addr.ip()
                ));
            }
        }
    }
    Ok(valid)
}

pub fn resolved_addrs_are_public(addrs: &[std::net::SocketAddr]) -> bool {
    !addrs.is_empty()
        && addrs
            .iter()
            .all(|addr| classify_host(&addr.ip().to_string()))
}

/// Dial-time DNS guard installed on every egress client: save-time
/// validation alone loses to rebinding (public at save, private at
/// dial). A public-looking name that resolves to any internal address
/// is refused at dial; internal names/IP literals (an explicit
/// allowInternal Ollama at 127.0.0.1 or `*.lan`) still resolve, since
/// classify_host already judged them internal. Consequence: a public
/// DDNS name pointing at a LAN address is refused even with
/// allowInternal — use the LAN IP or an internal hostname instead.
#[derive(Debug, Default)]
pub struct PublicOnlyDnsResolver;

impl reqwest::dns::Resolve for PublicOnlyDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<std::net::SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0))
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                    .collect();
            if classify_host(&host) && !resolved_addrs_are_public(&addrs) {
                return Err(format!(
                    "host {host} resolves to an internal address; refusing to dial"
                )
                .into());
            }
            if addrs.is_empty() {
                return Err(format!("host {host} resolved to no addresses").into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

pub fn public_only_dns_resolver() -> std::sync::Arc<PublicOnlyDnsResolver> {
    std::sync::Arc::new(PublicOnlyDnsResolver)
}

/// Redirect policy for credential-free catalog fetches: at most three hops,
/// http/https only, and every hop must stay on a publicly routable host, so
/// a compromised or MITM'd catalog cannot bounce the gateway at an internal
/// service. (reqwest already strips sensitive headers cross-host; these
/// fetches carry no credentials at all.)
pub fn public_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 3 {
            return attempt.error("too many catalog redirects");
        }
        let url = attempt.url();
        let scheme_ok = matches!(url.scheme(), "http" | "https");
        let host_ok = url.host_str().is_some_and(classify_host);
        let userinfo_free = url.username().is_empty() && url.password().is_none();
        if scheme_ok && host_ok && userinfo_free {
            attempt.follow()
        } else {
            attempt.error("catalog redirect to a non-public target refused")
        }
    })
}

/// Validate the per-account egress URL. Delegates to
/// `crate::upstream::egress::validate_proxy_url`, which owns the proxy rules
/// (scheme + explicit port); this wrapper adds the control-char guard and keeps
/// callers free of the egress module import. `None`/blank means direct, which is
/// always fine.
pub fn validate_proxy_url_of(url: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = url.map(str::trim).filter(|u| !u.is_empty()) else {
        return Ok(None);
    };
    for ch in raw.chars() {
        match ch {
            '\r' | '\n' | '\0' => return Err("proxy_url must not contain CR/LF/NUL".into()),
            c if (c as u32) < 0x20 => {
                return Err(format!(
                    "proxy_url must not contain control char U+{:04X}",
                    c as u32
                ))
            }
            _ => {}
        }
    }
    crate::upstream::egress::validate_proxy_url(raw).map_err(|e| format!("proxy_url: {e}"))?;
    Ok(Some(raw.to_string()))
}

// ── test verdict ────────────────────────────────────────────────────────────

/// Structured result of a per-connection test.
///
/// Shape (the contract the dashboard renders):
///
/// ```json
/// { "reachable": true, "latency_ms": 412, "model_count": 63,
///   "sample_models": ["gpt-4o"], "error": null,
///   "chat": { "ok": true, "model": "gpt-4o", "latency_ms": 380,
///             "detail": "connection ok" } }
/// ```
///
/// `reachable` means "the upstream `/models` listing answered and looked like a
/// models document"; `model_count`/`sample_models` carry what it showed (the
/// sample capped at [`ConnectionTestVerdict::SAMPLE_LIMIT`]); `error` is a
/// short human string that never interpolates the api key. `chat` is present
/// only when a chat probe was requested.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConnectionTestVerdict {
    pub reachable: bool,
    pub latency_ms: u64,
    pub model_count: u64,
    pub sample_models: Vec<String>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatProbeVerdict>,
}

/// Result of the optional chat probe. Mirrors the existing
/// `probe_connection` contract (`ok`/latency/detail) so both surfaces agree.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatProbeVerdict {
    pub ok: bool,
    pub model: String,
    pub latency_ms: u64,
    pub detail: String,
}

impl ConnectionTestVerdict {
    /// Cap the sample ids so a provider with 300 models does not blow up the
    /// response (or a log line that echoes it).
    pub const SAMPLE_LIMIT: usize = 8;

    pub fn unreachable(latency_ms: u64, error: impl Into<String>) -> Self {
        Self {
            reachable: false,
            latency_ms,
            model_count: 0,
            sample_models: Vec::new(),
            error: Some(error.into()),
            chat: None,
        }
    }

    pub fn ok(latency_ms: u64, model_count: u64, sample_models: Vec<String>) -> Self {
        Self {
            reachable: true,
            latency_ms,
            model_count,
            sample_models: sample_models.into_iter().take(Self::SAMPLE_LIMIT).collect(),
            error: None,
            chat: None,
        }
    }

    pub fn with_chat(mut self, chat: ChatProbeVerdict) -> Self {
        self.chat = Some(chat);
        self
    }
}

/// Extract model ids from a `/models` body, tolerating the shapes gateways
/// actually return: OpenAI `{data:[{id}]}`, Gemini `{models:[{name:"models/x"}]}`
/// and a bare array `[{id}]`.
pub fn model_ids_from_listing(body: &serde_json::Value) -> Vec<String> {
    let pick = |v: &serde_json::Value| -> Option<String> {
        v.get("id")
            .and_then(|i| i.as_str())
            .map(str::to_string)
            .or_else(|| {
                v.get("name")
                    .and_then(|n| n.as_str())
                    .map(|n| n.strip_prefix("models/").unwrap_or(n).to_string())
            })
    };
    let array = body
        .get("data")
        .and_then(|d| d.as_array())
        .or_else(|| body.get("models").and_then(|d| d.as_array()))
        .or_else(|| body.get("result").and_then(|d| d.as_array()))
        .or_else(|| body.as_array());
    array
        .map(|a| a.iter().filter_map(pick).collect())
        .unwrap_or_default()
}

// ── store ───────────────────────────────────────────────────────────────────

/// Which connections a batch hide/show applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchVisibilitySelector {
    Connections(Vec<String>),
    Provider(String),
    All,
}

/// One connection's result from a batch hide/show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchVisibilityOutcome {
    pub connection_id: String,
    pub provider: String,
    pub hidden_models: Vec<String>,
    pub entries_changed: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchVisibilityError {
    UnknownConnection(String),
    NoProviderConnections(String),
    Persist(String),
}

/// The exact stray demo row removed by the cleanup migration in
/// [`ProviderConnectionStore::new`]: provider `openai-compatible-ew`,
/// name `EW`, base `https://api.fortytwo.network/v1`, and inert — no
/// API key, no OAuth tokens, no manual/synced/hidden models. Anything
/// configured beyond that fingerprint is a real account, not the stray.
fn is_stray_demo_connection(c: &ProviderConnection) -> bool {
    c.provider == "openai-compatible-ew"
        && c.name == "EW"
        && c.base_url.as_deref().map(str::trim)
            == Some("https://api.fortytwo.network/v1")
        && c.api_key.as_deref().is_none_or(|k| k.trim().is_empty())
        && c.oauth.access_token.is_none()
        && c.oauth.refresh_token.is_none()
        && c.oauth.id_token.is_none()
        && c.model_list.is_empty()
        && c.synced_models.is_empty()
        && c.hidden_models.is_empty()
}

impl ProviderConnection {
    /// Declared custom kind, else the kind a legacy family id encodes.
    pub fn effective_custom_kind(&self) -> Option<crate::registry::CustomProviderKind> {
        self.custom_kind
            .as_deref()
            .and_then(crate::registry::CustomProviderKind::parse)
            .or_else(|| crate::registry::legacy_custom_kind(&self.provider))
    }
}

pub struct ProviderConnectionStore {
    /// Serializes every roster/extras mutation. Snapshot writers
    /// (upsert/remove/set_extras) clone, persist, then install, and
    /// write-lock writers (reorder, batch visibility, OAuth
    /// rotation) persist under the roster lock; without one lock
    /// across both styles, concurrent writers lose each other's
    /// accounts. Always taken before the roster/extras locks.
    mutate: std::sync::Mutex<()>,
    connections: std::sync::RwLock<Vec<ProviderConnection>>,
    extras: std::sync::RwLock<std::collections::HashMap<String, ConnectionExtras>>,
    path: std::path::PathBuf,
    extras_path: std::path::PathBuf,
    /// Bumped on every mutation (in `persist`): dashboard caches
    /// key on it, so a connection edit is visible immediately
    /// instead of after the cache TTL.
    generation: std::sync::atomic::AtomicU64,
    health: crate::StoreHealth,
}


fn clear_blank(field: &mut Option<String>) {
    if field.as_deref().is_some_and(|v| v.trim().is_empty()) {
        *field = None;
    }
}

/// Blank OAuth token/project fields clear to `None`, matching
/// `apply_connection`: a `Some("")`/whitespace token otherwise reads
/// as a credential to `is_some()` consumers, and a blank project id
/// shadows the metadata fallback. Shared by load/reload and by
/// `update_oauth` as the storage choke point; the token-response
/// layer (`apply_token_response`) preserves a stored refresh token
/// when a rotation returns it blank/absent, so a blank reaching
/// `update_oauth` is an explicit clear, not a rotation. Non-blank
/// values are kept verbatim, never trimmed.
fn normalize_blank_oauth(oauth: &mut crate::oauth::OAuthCredentials) {
    oauth.clear_blank_fields();
}

/// Blank sibling fields loaded from disk clear to `None`, matching
/// `apply_connection` (and its proxy/search normalization): a stored
/// blank api key reads as a credential, a blank base URL / api type /
/// chat path shadows the registry defaults, a blank account id
/// shadows the base-URL account parse, blank proxy/search values
/// are neither direct egress nor a search tag, and a blank
/// `custom_kind` declares no protocol yet persists and re-diffs as
/// if it did. In-memory only at load: rewriting the file here would
/// bypass `persist`'s unknown-field guard and could drop future
/// fields, so the normalized rows reach disk on the next guarded
/// persist (and re-normalize on every load until then).
fn normalize_blank_connection_fields(connections: &mut [ProviderConnection]) {
    for conn in connections.iter_mut() {
        for field in [
            &mut conn.custom_kind,
            &mut conn.api_key,
            &mut conn.base_url,
            &mut conn.api_type,
            &mut conn.chat_path,
            &mut conn.account_id,
            &mut conn.proxy_url,
            &mut conn.search_provider,
        ] {
            clear_blank(field);
        }
        normalize_blank_oauth(&mut conn.oauth);
    }
}

/// On-disk connection fields this build knows (both spellings).
/// Shared by `persist` and the boot rewrites so the unknown-field
/// guard cannot drift between them.
const CONNECTION_KNOWN_FIELDS: &[&str] = &[
    "oauth", "id", "provider", "custom_kind", "customKind", "name",
    "api_key", "apiKey", "base_url", "baseUrl", "allow_internal",
    "allowInternal", "allow_internal_inferred", "allowInternalInferred",
    "allow_internal_token_url", "allowInternalTokenUrl", "api_type",
    "apiType", "force_responses_upstream",
    "_omnirouteForceResponsesUpstream", "chat_path", "chatPath",
    "search_provider", "searchProvider", "account_id", "accountId",
    "proxy_url", "proxyUrl", "requires_plain_string_content",
    "requiresPlainStringContent", "model_list", "models",
    "synced_models", "model_metadata", "synced_at_ms",
    "hidden_models", "enabled", "priority", "created_at_ms",
    "free_lane_account", "freeLaneAccount",
];
const OAUTH_KNOWN_FIELDS: &[&str] = &[
    "access_token", "accessToken", "refresh_token", "refreshToken",
    "id_token", "idToken", "expires_at", "expiresAt", "project_id",
    "projectId", "provider_specific_data", "providerSpecificData",
];
/// On-disk extras fields this build knows (both spellings), plus the
/// `headers[]` entry fields.
const EXTRAS_KNOWN_FIELDS: &[&str] = &[
    "headers", "timeout_ms", "timeoutMs", "probe_model", "probeModel",
];
const HEADER_KNOWN_FIELDS: &[&str] = &["name", "value"];

/// Boot-time rewrite (stray cleanup, inferred-opt-in revocation)
/// through the same unknown-field guard as `persist`: serializing
/// the typed rows would silently drop unknown/future fields (incl.
/// `oauth.*`), so refuse and leave the file byte-identical. The
/// in-memory removal/revocation still applies (fail closed) and
/// repeats next boot until the operator removes the fields or
/// upgrades.
fn guarded_boot_rewrite(
    path: &std::path::Path,
    connections: &[ProviderConnection],
) -> Result<(), String> {
    let unknown = crate::unknown_array_record_fields(
        path,
        CONNECTION_KNOWN_FIELDS,
        Some(("oauth", OAUTH_KNOWN_FIELDS)),
    );
    if !unknown.is_empty() {
        return Err(crate::unknown_fields_persist_error(
            "provider-connections.json",
            &unknown,
        ));
    }
    let payload = serde_json::to_string_pretty(connections)
        .map_err(|e| format!("could not serialise provider connections: {e}"))?;
    write_private_json(path, &payload)
        .map_err(|e| format!("could not persist provider connections: {e}"))
}

/// Legacy internal records never self-authorize: a missing opt-in, or
/// one stamped `allow_internal_inferred` by an older build, is revoked
/// and the connection disabled until the operator explicitly opts in.
/// Returns how many records were revoked.
fn revoke_inferred_internal_opt_ins(connections: &mut [ProviderConnection]) -> usize {
    let mut revoked = 0usize;
    for conn in connections.iter_mut() {
        let internal = conn
            .base_url
            .as_deref()
            .is_some_and(url_host_is_internal);
        if conn.allow_internal.is_none() {
            conn.allow_internal = Some(false);
            conn.allow_internal_inferred = internal;
            if internal {
                conn.enabled = false;
                revoked += 1;
            }
        } else if conn.allow_internal == Some(true) && conn.allow_internal_inferred {
            conn.allow_internal = Some(false);
            if internal {
                conn.enabled = false;
            }
            revoked += 1;
        }
    }
    revoked
}

impl ProviderConnectionStore {
    /// Rotate a connection's OAuth credentials, keeping its project binding.
    /// `Ok(false)` = no such connection. `Err` = rotated tokens are live in
    /// memory but did **not** reach disk, so they will not survive a restart;
    /// the caller must surface that instead of claiming persistence.
    pub fn update_oauth(
        &self,
        id: &str,
        oauth: crate::oauth::OAuthCredentials,
    ) -> Result<bool, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = connections.iter_mut().find(|c| c.id == id) else {
            return Ok(false);
        };
        let mut oauth = oauth;
        // Refresh/exchange change tokens, not project assignment or
        // operator configuration: discovery or a metadata edit (a
        // rotated clientSecret, a retargeted tokenUrl) can land while
        // the token endpoint is in flight, and the caller's snapshot
        // must not resurrect the stale values over it.
        oauth.project_id = conn.oauth.project_id.clone();
        oauth.provider_specific_data = conn.oauth.provider_specific_data.clone();
        // A blank rotated token is no credential, not a stored one:
        // clear it like load/apply instead of persisting Some("").
        // Normalize after preserving so a blank preserved project_id
        // clears too instead of being re-persisted.
        normalize_blank_oauth(&mut oauth);
        conn.oauth = oauth;
        self.persist(&connections)?;
        Ok(true)
    }

    /// Point a connection at a different upstream project, keeping its tokens.
    /// A blank project clears the binding to `None`, matching
    /// load/apply blank-clearing: `Some("")` would shadow the
    /// metadata project fallback. Non-blank values are verbatim.
    pub fn update_project(
        &self,
        id: &str,
        project: String,
    ) -> Result<Option<crate::oauth::OAuthCredentials>, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let Some(conn) = connections.iter_mut().find(|c| c.id == id) else {
            return Ok(None);
        };
        conn.oauth.project_id = Some(project);
        clear_blank(&mut conn.oauth.project_id);
        let oauth = conn.oauth.clone();
        self.persist(&connections)?;
        Ok(Some(oauth))
    }

    pub fn new(data_dir: &std::path::Path) -> Self {
        let path = data_dir.join("provider-connections.json");
        // Per-entry salvage + quarantine: corrupt must never read as
        // "no connections" and then be overwritten by the first upsert,
        // destroying every stored credential.
        let mut seen_ids = std::collections::HashSet::new();
        let (mut connections, mut load_error, mut write_blocked) =
            crate::load_json_array_salvage::<ProviderConnection, _>(&path, |conn| {
                !conn.provider.trim().is_empty()
                    && (conn.id.is_empty() || seen_ids.insert(conn.id.clone()))
            });
        let before = connections.len();
        connections.retain(|c| !is_stray_demo_connection(c));
        if connections.len() != before && !crate::read_only_mode() && !write_blocked {
            tracing::warn!(
                removed = before - connections.len(),
                "removed stray inert demo connection(s) from provider-connections.json"
            );
            if let Err(e) = guarded_boot_rewrite(&path, &connections) {
                tracing::warn!(path = %path.display(), error = %e,
                    "failed to persist stray-connection cleanup; it will repeat next boot");
            }
        }
        // After the stray-demo retain, so blank-field rows keep their
        // existing fingerprint outcome; only blank -> None changes.
        normalize_blank_connection_fields(&mut connections);
        let inferred = revoke_inferred_internal_opt_ins(&mut connections);
        if inferred > 0 {
            tracing::warn!(
                inferred,
                "provider-connections.json: legacy internal base_url(s) had no explicit allow_internal opt-in; opt-in revoked and connection(s) disabled — re-enable in the dashboard with Allow internal address ticked if deliberate"
            );
            if !crate::read_only_mode() {
                eprintln!(
                    "[SECURITY] WARNING: {inferred} legacy internal provider connection(s) disabled: no explicit allow_internal opt-in on record; re-enable in the dashboard with Allow internal address ticked if deliberate"
                );
            }
            if !crate::read_only_mode() && !write_blocked {
                if let Err(e) = guarded_boot_rewrite(&path, &connections) {
                    tracing::warn!(path = %path.display(), error = %e,
                        "failed to persist allow_internal revocation; it will repeat next boot");
                }
            }
        }
        let extras_path = data_dir.join("provider-connection-extras.json");
        let (extras, extras_error, extras_blocked) =
            crate::load_json_map_salvage::<ConnectionExtras, _>(&extras_path, |_, _| true);
        let extras: std::collections::HashMap<String, ConnectionExtras> =
            extras.into_iter().collect();
        if load_error.is_none() {
            load_error = extras_error;
        }
        write_blocked = write_blocked || extras_blocked;
        Self {
            mutate: std::sync::Mutex::new(()),
            connections: std::sync::RwLock::new(connections),
            extras: std::sync::RwLock::new(extras),
            path,
            extras_path,
            generation: std::sync::atomic::AtomicU64::new(0),
            health: crate::StoreHealth::new(load_error, write_blocked),
        }
    }

    pub fn load_error(&self) -> Option<String> {
        self.health.load_error()
    }

    pub fn reload(&self) {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        // Health clears only when BOTH documents landed valid
        // (or legitimately absent); either still corrupt keeps
        // writes blocked with the fresh reason.
        let mut reload_error: Option<String> = None;
        match crate::read_regular_file_to_string(&self.path) {
            Ok(text) => {
                match serde_json::from_str::<Vec<ProviderConnection>>(&text) {
                    Ok(mut connections) => {
                        // Same revocation as first load: a restore/import
                        // landing legacy internal records must not re-arm
                        // them through the reload path.
                        normalize_blank_connection_fields(&mut connections);
                        revoke_inferred_internal_opt_ins(&mut connections);
                        *self.connections.write().unwrap_or_else(|e| e.into_inner()) =
                            connections;
                        self.generation
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    Err(e) => {
                        reload_error = Some(format!(
                            "provider-connections.json is corrupt ({e}); writes blocked"
                        ));
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.connections.write().unwrap_or_else(|e| e.into_inner()) = Vec::new();
                self.generation
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(e) => {
                tracing::warn!(error = %e, "provider connections reload failed; keeping live records");
                reload_error = Some(format!(
                    "provider-connections.json cannot be read ({e}); writes blocked"
                ));
            }
        }
        match crate::read_regular_file_to_string(&self.extras_path) {
            Ok(text) => {
                match serde_json::from_str::<
                    std::collections::HashMap<String, ConnectionExtras>,
                >(&text)
                {
                    Ok(extras) => {
                        *self.extras.write().unwrap_or_else(|e| e.into_inner()) = extras;
                    }
                    Err(e) => {
                        reload_error.get_or_insert_with(|| {
                            format!(
                                "provider-connection-extras.json is corrupt ({e}); writes blocked"
                            )
                        });
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                *self.extras.write().unwrap_or_else(|e| e.into_inner()) =
                    std::collections::HashMap::new();
            }
            Err(e) => {
                reload_error.get_or_insert_with(|| {
                    format!(
                        "provider-connection-extras.json cannot be read ({e}); writes blocked"
                    )
                });
            }
        }
        match reload_error {
            Some(error) => self.health.block_after_reload(error),
            None => self.health.clear_after_reload(),
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn persist(&self, connections: &[ProviderConnection]) -> Result<(), String> {
        // Unknown/future connection fields (incl. oauth.*) on disk
        // would be dropped by this rewrite; refuse (GAP6 G2).
        let unknown = crate::unknown_array_record_fields(
            &self.path,
            CONNECTION_KNOWN_FIELDS,
            Some(("oauth", OAUTH_KNOWN_FIELDS)),
        );
        if !unknown.is_empty() {
            return Err(crate::unknown_fields_persist_error(
                "provider-connections.json",
                &unknown,
            ));
        }
        self.health
            .check_persist("provider connection store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        // Bump even if the write then fails: the in-memory roster
        // already changed, and caches must not serve the old one.
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // Never write an empty file on serialisation failure: that would
        // destroy every stored credential while reporting success.
        let payload = serde_json::to_string_pretty(connections)
            .map_err(|e| format!("could not serialise provider connections: {e}"))?;
        write_private_json(&self.path, &payload)
            .map_err(|e| format!("could not persist provider connections: {e}"))
    }

    /// Unknown/future extras fields (incl. `headers.*`) on disk would
    /// be dropped by a typed rewrite; refuse (GAP6 G2), like
    /// `persist` for the connections document.
    fn check_extras_persistable(&self) -> Result<(), String> {
        let unknown = crate::unknown_map_record_fields(
            &self.extras_path,
            EXTRAS_KNOWN_FIELDS,
            Some(("headers", HEADER_KNOWN_FIELDS)),
        );
        if unknown.is_empty() {
            Ok(())
        } else {
            Err(crate::unknown_fields_persist_error(
                "provider-connection-extras.json",
                &unknown,
            ))
        }
    }

    /// Preflight for connection removal: extras are dropped after the
    /// connections persist, so a refused extras rewrite would leave
    /// the connection already gone. Check first — but only when this
    /// connection has an extras entry to rewrite; removing an
    /// extras-less connection never touches the sidecar, so unknown
    /// fields elsewhere must not block it. Callers hold `mutate`, so
    /// no other writer can add the entry between check and removal.
    fn check_extras_removal_persistable(&self, id: &str) -> Result<(), String> {
        let has_entry = self
            .extras
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(id);
        if has_entry {
            self.check_extras_persistable()
        } else {
            Ok(())
        }
    }

    fn persist_extras(
        &self,
        extras: &std::collections::HashMap<String, ConnectionExtras>,
    ) -> Result<(), String> {
        self.check_extras_persistable()?;
        self.health
            .check_persist("provider connection store is read-only")
            .map_err(|e| format!("persist blocked: {e}"))?;
        self.generation
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // An empty extras row carries no information: drop it so the sidecar
        // does not grow one entry per connection a user once typed a header
        // into.
        let trimmed: std::collections::HashMap<&String, &ConnectionExtras> =
            extras.iter().filter(|(_, v)| !v.is_empty()).collect();
        let payload = serde_json::to_string_pretty(&trimmed)
            .map_err(|e| format!("could not serialise connection extras: {e}"))?;
        write_private_json(&self.extras_path, &payload)
            .map_err(|e| format!("could not persist connection extras: {e}"))
    }

    /// Every connection, with api keys masked when `mask`.
    pub fn list(&self, mask: bool) -> Vec<ProviderConnection> {
        let snapshot = self
            .connections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        snapshot
            .into_iter()
            .map(|mut x| {
                if mask {
                    x.oauth.redact();
                    if let Some(url) = x.proxy_url.take() {
                        x.proxy_url = Some(crate::upstream::egress::mask_proxy_url(&url));
                    }
                }
                if mask && x.api_key.is_some() {
                    x.api_key = Some(mask_key(x.api_key.as_deref().unwrap_or("")));
                }
                x
            })
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<ProviderConnection> {
        self.connections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|x| x.id == id)
            .cloned()
    }

    /// Every connection's extras (secret-redaction seeding needs
    /// all custom header values, not one connection at a time).
    pub fn all_extras(&self) -> Vec<ConnectionExtras> {
        self.extras
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// The connection's extras (headers + timeout). An unknown id reads as
    /// empty rather than erroring, so callers need no special case.
    pub fn extras(&self, id: &str) -> ConnectionExtras {
        self.extras
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .unwrap_or_default()
    }

    /// Replace a connection's extras. Headers are sanitized here, so an
    /// injection payload never reaches disk, and a masked value is refused
    /// here too so no caller can overwrite a secret with its own mask.
    pub fn set_extras(&self, id: &str, extras: ConnectionExtras) -> Result<(), String> {
        reject_masked_header_values(&extras.headers)?;
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        // Same write-lock discipline as `upsert` (see there).
        let mut stored = self.extras.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = stored.clone();
        let extras = extras.normalized();
        if extras.is_empty() {
            snapshot.remove(id);
        } else {
            snapshot.insert(id.to_string(), extras);
        }
        self.persist_extras(&snapshot)?;
        *stored = snapshot;
        Ok(())
    }

    /// Hide or show `models` across many connections in one locked,
    /// single-persist update. Validation (unknown ids, empty provider
    /// match) happens before any mutation, and the in-memory list is
    /// only replaced after the file write succeeds, so a refused or
    /// failed batch changes nothing. A batch that changes no entries
    /// skips the write entirely.
    pub fn batch_models_visibility(
        &self,
        hide: bool,
        models: &[String],
        selector: &BatchVisibilitySelector,
    ) -> Result<Vec<BatchVisibilityOutcome>, BatchVisibilityError> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let targets: Vec<usize> = match selector {
            BatchVisibilitySelector::Connections(ids) => {
                let mut targets = Vec::with_capacity(ids.len());
                for id in ids {
                    match connections.iter().position(|c| &c.id == id) {
                        Some(pos) => targets.push(pos),
                        None => {
                            return Err(BatchVisibilityError::UnknownConnection(id.clone()));
                        }
                    }
                }
                targets
            }
            BatchVisibilitySelector::Provider(provider) => {
                let targets: Vec<usize> = connections
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| &c.provider == provider)
                    .map(|(pos, _)| pos)
                    .collect();
                if targets.is_empty() {
                    return Err(BatchVisibilityError::NoProviderConnections(
                        provider.clone(),
                    ));
                }
                targets
            }
            BatchVisibilitySelector::All => (0..connections.len()).collect(),
        };
        let mut snapshot = connections.clone();
        let mut outcomes = Vec::with_capacity(targets.len());
        let mut total_changed = 0usize;
        for pos in targets {
            let conn = &mut snapshot[pos];
            let mut entries_changed = 0usize;
            if hide {
                for model in models {
                    if !conn.hidden_models.contains(model) {
                        conn.hidden_models.push(model.clone());
                        entries_changed += 1;
                    }
                }
            } else {
                let before = conn.hidden_models.len();
                conn.hidden_models.retain(|model| !models.contains(model));
                entries_changed = before - conn.hidden_models.len();
            }
            total_changed += entries_changed;
            outcomes.push(BatchVisibilityOutcome {
                connection_id: conn.id.clone(),
                provider: conn.provider.clone(),
                hidden_models: conn.hidden_models.clone(),
                entries_changed,
            });
        }
        if total_changed > 0 {
            self.persist(&snapshot)
                .map_err(BatchVisibilityError::Persist)?;
            *connections = snapshot;
        }
        Ok(outcomes)
    }

    /// Explicit priorities for one provider's connections, by id. Only
    /// connections the operator has reordered appear; selection treats a
    /// missing entry as "no preference expressed".
    pub fn priorities_for(&self, provider: &str) -> std::collections::HashMap<String, u32> {
        self.connections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|c| c.provider == provider)
            .filter_map(|c| c.priority.map(|p| (c.id.clone(), p)))
            .collect()
    }

    /// Reorder one provider's connections into `ids` order and stamp
    /// priorities 1..=n. `ids` must be an exact permutation of the
    /// provider's current connection ids — a partial or stale list is
    /// refused whole rather than silently dropping or inventing accounts.
    /// Other providers keep their positions in the file. The in-memory
    /// list is only replaced after the persist succeeds.
    pub fn reorder(&self, provider: &str, ids: &[String]) -> Result<(), String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let current: Vec<String> = connections
            .iter()
            .filter(|c| c.provider == provider)
            .map(|c| c.id.clone())
            .collect();
        if current.is_empty() {
            return Err(format!("no connections for provider '{provider}'"));
        }
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if !seen.insert(id.as_str()) {
                return Err(format!("duplicate connection id '{id}' in reorder"));
            }
            if !current.iter().any(|c| c == id) {
                return Err(format!(
                    "connection '{id}' does not belong to provider '{provider}'"
                ));
            }
        }
        if ids.len() != current.len() {
            return Err(format!(
                "reorder for provider '{provider}' must list all {} connections, got {}",
                current.len(),
                ids.len()
            ));
        }
        let rank: std::collections::HashMap<&str, u32> = ids
            .iter()
            .enumerate()
            .map(|(i, id)| (id.as_str(), i as u32 + 1))
            .collect();
        let mut snapshot = connections.clone();
        for conn in snapshot.iter_mut().filter(|c| c.provider == provider) {
            conn.priority = rank.get(conn.id.as_str()).copied();
        }
        // Provider slots keep their places in the file; the provider's own
        // rows fill them in the requested order.
        let mut ordered: std::collections::VecDeque<ProviderConnection> = ids
            .iter()
            .map(|id| {
                snapshot
                    .iter()
                    .find(|c| &c.id == id)
                    .expect("permutation validated above")
                    .clone()
            })
            .collect();
        for slot in snapshot.iter_mut().filter(|c| c.provider == provider) {
            *slot = ordered.pop_front().expect("permutation validated above");
        }
        self.persist(&snapshot)?;
        *connections = snapshot;
        Ok(())
    }

    pub fn upsert(&self, conn: ProviderConnection) -> Result<(), String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        // Hold the write lock across snapshot + persist + swap: creates
        // spawn an immediate model sync that upserts too, and two
        // snapshot-swap writers interleaving silently drop each other's
        // rows (a just-added account vanished from the store).
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = connections.clone();
        if let Some(pos) = snapshot.iter().position(|x| x.id == conn.id) {
            snapshot[pos] = conn;
        } else {
            snapshot.push(conn);
        }
        self.persist(&snapshot)?;
        *connections = snapshot;
        Ok(())
    }

    /// Insert only if the id is unused, atomically under the mutation
    /// lock. `Ok(false)` = duplicate id; the stored row is untouched.
    /// Create uses this so a double-submit/import collision 409s
    /// instead of silently clobbering the existing account.
    pub fn insert_new(&self, conn: ProviderConnection) -> Result<bool, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        if connections.iter().any(|x| x.id == conn.id) {
            return Ok(false);
        }
        let mut snapshot = connections.clone();
        snapshot.push(conn);
        self.persist(&snapshot)?;
        *connections = snapshot;
        Ok(true)
    }

    /// Upsert only if the current row still equals `expected`
    /// (`None` = id still unused), atomically under the mutation
    /// lock. `Ok(false)` = a concurrent writer changed the row;
    /// nothing is overwritten.
    pub fn upsert_if_unchanged(
        &self,
        expected: Option<&ProviderConnection>,
        conn: ProviderConnection,
    ) -> Result<bool, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let current = connections.iter().find(|x| x.id == conn.id);
        let unchanged = match (expected, current) {
            (None, None) => true,
            (Some(expected), Some(current)) => {
                serde_json::to_value(expected).ok() == serde_json::to_value(current).ok()
            }
            _ => false,
        };
        if !unchanged {
            return Ok(false);
        }
        let mut snapshot = connections.clone();
        if let Some(pos) = snapshot.iter().position(|x| x.id == conn.id) {
            snapshot[pos] = conn;
        } else {
            snapshot.push(conn);
        }
        self.persist(&snapshot)?;
        *connections = snapshot;
        Ok(true)
    }

    /// Remove only if the current row still equals `expected`.
    pub fn remove_if_unchanged(
        &self,
        expected: &ProviderConnection,
    ) -> Result<bool, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let unchanged = connections
            .iter()
            .find(|x| x.id == expected.id)
            .is_some_and(|current| {
                serde_json::to_value(expected).ok() == serde_json::to_value(current).ok()
            });
        if !unchanged {
            return Ok(false);
        }
        self.check_extras_removal_persistable(&expected.id)?;
        let mut snapshot = connections.clone();
        snapshot.retain(|x| x.id != expected.id);
        self.persist(&snapshot)?;
        *connections = snapshot;
        drop(connections);
        let mut extras = self.extras.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = extras.clone();
        if snapshot.remove(&expected.id).is_some() {
            self.persist_extras(&snapshot)?;
            *extras = snapshot;
        }
        Ok(true)
    }

    /// Batch upsert with one persist: distribute over hundreds of
    /// accounts must not clone + rewrite the whole store per account.
    /// All-or-nothing — a persist failure changes nothing.
    pub fn upsert_many(&self, conns: Vec<ProviderConnection>) -> Result<(), String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = connections.clone();
        for conn in conns {
            if let Some(pos) = snapshot.iter().position(|x| x.id == conn.id) {
                snapshot[pos] = conn;
            } else {
                snapshot.push(conn);
            }
        }
        self.persist(&snapshot)?;
        *connections = snapshot;
        Ok(())
    }

    /// Remove the connection and everything keyed to it, so a re-created id
    /// does not inherit a dead account's headers.
    pub fn remove(&self, id: &str) -> Result<bool, String> {
        let _gate = crate::server::admin::gate_apply_lock();
        let _mutate = self.mutate.lock().unwrap_or_else(|e| e.into_inner());
        // Same write-lock discipline as `upsert` (see there).
        let mut connections = self.connections.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = connections.clone();
        let before = snapshot.len();
        snapshot.retain(|x| x.id != id);
        if snapshot.len() == before {
            return Ok(false);
        }
        self.check_extras_removal_persistable(id)?;
        self.persist(&snapshot)?;
        *connections = snapshot;
        drop(connections);
        let mut extras = self.extras.write().unwrap_or_else(|e| e.into_inner());
        let mut snapshot = extras.clone();
        if snapshot.remove(id).is_some() {
            self.persist_extras(&snapshot)?;
            *extras = snapshot;
        }
        Ok(true)
    }

    /// Distinct provider ids across connections, without cloning the
    /// connections themselves (prefix resolution runs per request).
    pub fn provider_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        for conn in self.connections.read().unwrap_or_else(|e| e.into_inner()).iter() {
            if !ids.contains(&conn.provider) {
                ids.push(conn.provider.clone());
            }
        }
        ids
    }

    pub fn all_unmasked(&self) -> Vec<ProviderConnection> {
        self.connections
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Borrow the connections under the read lock. Per-model lookups
    /// (capabilities, format, hidden) run once per listed model; cloning
    /// every connection — synced model lists and metadata included — for
    /// each one made /v1/models quadratic after a large import.
    pub fn with_connections<R>(&self, f: impl FnOnce(&[ProviderConnection]) -> R) -> R {
        f(&self.connections.read().unwrap_or_else(|e| e.into_inner()))
    }
}

/// Write a secret-bearing JSON file atomically with 0600.
///
/// These files hold upstream API keys and header values in plaintext, so they
/// must not be world-readable — the default umask created them 0644, which on a
/// shared host is every credential on the box. Temp file at 0600 + rename also
/// makes the update atomic.
pub(crate) fn write_private_json(
    path: &std::path::Path,
    payload: &str,
) -> std::io::Result<()> {
    crate::write_secret_file(path, payload)
}

pub fn mask_key(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        "••••".to_string()
    } else {
        format!(
            "{}••••{}",
            chars[..4].iter().collect::<String>(),
            chars[chars.len() - 4..].iter().collect::<String>()
        )
    }
}

// ── HTTP surface ────────────────────────────────────────────────────────────

/// `POST /v1/provider-connections/{id}/probe` — reachability + key + optional
/// chat verdict for one connection.
///
/// Body (all optional): `{"chat": bool, "model": "..."}`. The `/models` probe
/// always runs because it is the cheap, format-agnostic way to prove the base
/// URL and key are good; the chat probe costs a real upstream completion and so
/// is opt-in (`chat: true`) or implied when a `model` is pinned.
///
/// The api key is never logged and never echoed: it only ever lands in the auth
/// header this module builds, via the shared `build_upstream_request`.
pub async fn provider_connection_probe(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let Some(conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    if let Err(e) = crate::server::admin::internal_connection_probe_gate(&state, &headers, &conn) {
        return e.into();
    }
    let request: serde_json::Value = match crate::parse_json_object_body(&body) {
        Ok(request) => request,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    let pinned_model = request
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::to_string)
        .filter(|m| !m.trim().is_empty());
    let want_chat = request
        .get("chat")
        .and_then(|c| c.as_bool())
        .unwrap_or(pinned_model.is_some());

    let verdict = test_connection(&state, &conn, pinned_model, want_chat, crate::server::auth::is_admin_key_credential(&state, &headers)).await;
    (axum::http::StatusCode::OK, Json(verdict)).into_response()
}

/// Run the two-stage probe and assemble the verdict. Split out of the handler so
/// it can be driven without a router.
pub async fn test_connection(
    state: &Arc<crate::server::AppState>,
    conn: &ProviderConnection,
    pinned_model: Option<String>,
    want_chat: bool,
    admin_triggered: bool,
) -> ConnectionTestVerdict {
    let extras = state.provider_connections.extras(&conn.id);
    let timeout = effective_timeout_ms(&extras, state.config.request_timeout_ms);

    let Some(base) = crate::server::admin::connection_probe_creds(state, conn)
        .1
        .filter(|b| !b.trim().is_empty())
    else {
        return ConnectionTestVerdict::unreachable(0, "no upstream base URL configured");
    };
    // Shape rules run on every probe too, not just on write, but internal
    // hosts stay allowed: this is a stored, management-authenticated
    // connection the operator configured, and save/sync/chat already dial
    // the same base (a local vLLM/Ollama account). A public-only probe
    // reported those accounts unreachable while they served traffic, and
    // its error named an `allow_internal` switch that does not exist.
    if let Err(e) = validate_base_url_resolved(&base, conn.ssrf_policy()).await {
        return ConnectionTestVerdict::unreachable(0, format!("base URL rejected: {e}"));
    }
    // Post-await re-gate on the fresh row: designation/internal
    // retarget during DNS validation must not be probed for admin.
    let fresh;
    let conn = if admin_triggered {
        let Some(row) = state.provider_connections.get(&conn.id) else {
            return ConnectionTestVerdict::unreachable(0, "connection deleted");
        };
        if row.free_lane_account
            || crate::server::admin::connection_dial_is_internal(state, &row)
        {
            return ConnectionTestVerdict::unreachable(
                0,
                "internal or free-lane provider connection not probed for an admin API key",
            );
        }
        fresh = row;
        &fresh
    } else {
        conn
    };

    // Search providers have no models listing: the key/search probe
    // is the verdict, not an unreachable listing.
    let is_search = crate::search::SearchKind::resolve(
        conn.search_provider.as_deref(),
        &conn.provider,
        conn.base_url.as_deref(),
    )
    .is_some();
    let mut verdict = if is_search {
        match state.registry.get(&conn.provider) {
            Some(entry) => {
                let outcome =
                    crate::server::admin::test_key_connection(state, conn, &entry).await;
                let (ok, latency, detail) = (outcome.ok, outcome.latency_ms, outcome.detail);
                if ok {
                    ConnectionTestVerdict::ok(latency, 0, Vec::new())
                } else if detail.contains("key not proven") && want_chat {
                    // Chat probe below decides; listing absence is not
                    // unreachability.
                    ConnectionTestVerdict::ok(latency, 0, Vec::new())
                } else {
                    ConnectionTestVerdict::unreachable(latency, detail)
                }
            }
            None => ConnectionTestVerdict::unreachable(
                0,
                format!("provider '{}' not registered", conn.provider),
            ),
        }
    } else {
        match probe_models_listing(state, conn, &base, timeout).await {
        Ok((latency, ids)) => {
            let count = ids.len() as u64;
            ConnectionTestVerdict::ok(latency, count, ids)
        }
            Err((latency, err)) => ConnectionTestVerdict::unreachable(latency, err),
        }
    };

    if want_chat {
        match pinned_model.or_else(|| {
            conn.model_list
                .iter()
                .find(|m| {
                    !crate::server::admin::is_retired_probe_model(&conn.provider, m)
                })
                .cloned()
        }) {
            Some(model) => {
                let (ok, latency, detail) = crate::server::admin::probe_connection_with_model(
                    state,
                    conn,
                    Some(model.clone()),
                )
                .await;
                verdict.chat = Some(ChatProbeVerdict {
                    ok,
                    model,
                    latency_ms: latency,
                    detail,
                });
            }
            None => {
                verdict.chat = Some(ChatProbeVerdict {
                    ok: false,
                    model: String::new(),
                    latency_ms: 0,
                    detail:
                        "no model to probe; pass {\"model\":\"...\"} or add one to the connection"
                            .into(),
                });
            }
        }
    }
    verdict
}

/// GET `{base}/models` and read the ids out of the answer.
async fn probe_models_listing(
    state: &Arc<crate::state::AppState>,
    conn: &ProviderConnection,
    base: &str,
    _timeout_ms: u64,
) -> Result<(u64, Vec<String>), (u64, String)> {
    let Some(entry) = state.registry.get(&conn.provider) else {
        return Err((0, format!("provider '{}' not registered", conn.provider)));
    };
    let started = std::time::Instant::now();
    let key = crate::server::admin::connection_probe_creds(state, conn).0;
    match crate::server::admin::fetch_models_listing(state, conn, &entry, base, key).await {
        Ok((models, _metadata)) => Ok((started.elapsed().as_millis() as u64, models)),
        Err((_status, detail)) => Err((started.elapsed().as_millis() as u64, detail)),
    }
}

/// Keep an upstream error snippet short and free of newlines, so a giant HTML
/// error page cannot flood the response or a log line.
fn clip(text: &str, max: usize) -> String {
    text.chars()
        .take(max)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .to_string()
}

fn extras_json(extras: &ConnectionExtras) -> serde_json::Value {
    serde_json::json!({
        "headers": mask_headers(&extras.headers)
            .into_iter()
            .map(|(n, v)| serde_json::json!({"name": n, "value": v}))
            .collect::<Vec<_>>(),
        "timeoutMs": extras.timeout_ms,
    })
}

/// `GET /v1/provider-connections/{id}/extras` — header names + masked values.
pub async fn provider_connection_extras_get(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    if state.provider_connections.get(&id).is_none() {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    }
    (
        axum::http::StatusCode::OK,
        Json(extras_json(&state.provider_connections.extras(&id))),
    )
        .into_response()
}

/// `PUT /v1/provider-connections/{id}/extras` — replace headers / timeout.
///
/// Body: `{"headers":[{"name","value"}],"timeoutMs":N}` or a bare header array.
/// Returns 400 with the offending entry's reason when a name or value fails the
/// injection guard, and likewise when a value still carries the `••••` mask
/// from a read — a replace-all PUT must never overwrite a secret with its
/// own mask.
pub async fn provider_connection_extras_put(
    State(state): State<Arc<crate::server::AppState>>,
    headers: axum::http::HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    if let Err(e) = crate::server::auth::require_management(&state, &headers) {
        return e.into();
    }
    let _gate = crate::server::admin::gate_apply_lock();
    let Some(conn) = state.provider_connections.get(&id) else {
        return crate::errors::ApiError::new(404, format!("connection '{id}' not found")).into();
    };
    let mut extras = match parse_extras(&body) {
        Ok(e) => e,
        Err(e) => return crate::errors::ApiError::new(400, e).into(),
    };
    if let Err(e) = sanitize_headers(&extras.headers) {
        return crate::errors::ApiError::new(400, e).into();
    }
    if let Err(e) = reject_masked_header_values(&extras.headers) {
        return crate::errors::ApiError::new(400, e).into();
    }
    // Custom headers change internal request semantics (Host/auth),
    // and a timeout change can strangle the local provider: changing
    // either on an opted-in internal connection is operator-tier,
    // same as any other mutation of that connection.
    let internal_conn = crate::server::admin::connection_dial_is_internal(&state, &conn);
    let current_extras = state.provider_connections.extras(&id);
    if (internal_conn || conn.free_lane_account)
        && (extras.headers != current_extras.headers
            || extras.timeout_ms != current_extras.timeout_ms)
    {
        if let Err(e) = crate::server::auth::require_not_admin_key(
            &state,
            &headers,
            "changing headers or timeout on an internal or free-lane provider endpoint",
        ) {
            return e.into();
        }
    }
    // The probe-model cache is gateway-written state, not part of the
    // replace-all headers/timeout contract: a PUT must not wipe it.
    extras.probe_model = state.provider_connections.extras(&id).probe_model;
    let header_count = extras.headers.len();
    let timeout_ms = extras.timeout_ms;
    if let Err(e) = state.provider_connections.set_extras(&id, extras) {
        state.audit(
            "provider_connection.extras",
            format!("id={id} persist failed"),
            false,
        );
        return crate::errors::ApiError::new(500, e).into();
    }
    // Header names/values can carry credentials: count only.
    state.audit(
        "provider_connection.extras",
        format!("id={id} headers={header_count} timeout_ms={timeout_ms:?}"),
        true,
    );
    (
        axum::http::StatusCode::OK,
        Json(extras_json(&state.provider_connections.extras(&id))),
    )
        .into_response()
}

/// Routes this module owns. Merge with
/// `.merge(crate::server::providers_admin::router())` in the server builder.
pub fn router() -> axum::Router<Arc<crate::server::AppState>> {
    use axum::routing::{get, post};
    axum::Router::new()
        .route(
            "/v1/provider-connections/{id}/probe",
            post(provider_connection_probe),
        )
        .route(
            "/v1/provider-connections/{id}/extras",
            get(provider_connection_extras_get).put(provider_connection_extras_put),
        )
}

#[cfg(test)]
mod header_guard_tests {
    use super::*;

    #[test]
    fn header_names_reject_injection_and_controls() {
        for bad in ["X-Test\r\nX-Evil: 1", "X-Test\nX-Evil: 1", "\r", "\n", "\0"] {
            assert!(
                sanitize_header_name(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        for bad in ["", "   ", "X:Y", "X Y", "X\tY", "\u{7f}", "\u{1}"] {
            assert!(
                sanitize_header_name(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let long = "x".repeat(257);
        assert!(
            sanitize_header_name(&long).is_err(),
            "oversized name must be rejected"
        );
        for ok in [
            "X-Custom",
            "X-Api-Key",
            "anthropic-version",
            "  X-Trim  ",
            "X-Ünicode",
        ] {
            assert!(sanitize_header_name(ok).is_ok(), "{ok:?} must be accepted");
        }
        assert_eq!(sanitize_header_name("  X-Trim  ").unwrap(), "X-Trim");
    }

    #[test]
    fn header_values_reject_cr_lf_but_allow_blanks_and_utf8() {
        for bad in ["a\r\nX-Evil: 1", "\n", "\0", "\u{1}"] {
            assert!(
                sanitize_header_value(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
        assert_eq!(sanitize_header_value("").unwrap(), "");
        assert_eq!(
            sanitize_header_value("Bearer abc 123").unwrap(),
            "Bearer abc 123"
        );
        assert_eq!(sanitize_header_value("值").unwrap(), "值");
        let long = "v".repeat(8193);
        assert!(sanitize_header_value(&long).is_err());
    }

    #[test]
    fn sanitize_headers_dedupes_case_insensitively_and_reports_the_offender() {
        let headers = vec![
            ConnectionHeader {
                name: "X-A".into(),
                value: "1".into(),
            },
            ConnectionHeader {
                name: "x-a".into(),
                value: "2".into(),
            },
        ];
        assert!(
            sanitize_headers(&headers).is_err(),
            "duplicate names must be refused"
        );

        let ok = sanitize_headers(&[
            ConnectionHeader {
                name: " X-A ".into(),
                value: "1".into(),
            },
            ConnectionHeader {
                name: "X-B".into(),
                value: "".into(),
            },
        ])
        .unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[0].name, "X-A");
        assert_eq!(ok[0].value, "1");
        assert_eq!(ok[1].value, "");
    }

    #[test]
    fn header_values_are_masked_on_read_and_normalized_on_write() {
        let extras = ConnectionExtras {
            headers: vec![
                ConnectionHeader {
                    name: "X-Tenant".into(),
                    value: "acme-secret-token".into(),
                },
                ConnectionHeader {
                    name: "X-Flag".into(),
                    value: "".into(),
                },
            ],
            timeout_ms: None,
            probe_model: None,
        };
        // The JSON view: names verbatim, values unrecoverable, blanks stay blank.
        let masked = mask_headers(&extras.headers);
        assert_eq!(
            masked[0],
            ("X-Tenant".to_string(), "acme••••oken".to_string())
        );
        assert_eq!(masked[1], ("X-Flag".to_string(), String::new()));
        assert!(!format!("{masked:?}").contains("acme-secret-token"));

        // A write normalizes away an injected row.
        let mut dirty = extras.clone();
        dirty.headers.push(ConnectionHeader {
            name: "X-Evil\r\nX-Inject".into(),
            value: "1".into(),
        });
        let clean = dirty.normalized();
        assert_eq!(clean.headers.len(), 2);
        assert_eq!(clean.headers[0].name, "X-Tenant");

        // effective_headers hands the real values to the transport.
        assert_eq!(
            effective_headers(&clean),
            vec![
                ("X-Tenant".to_string(), "acme-secret-token".to_string()),
                ("X-Flag".to_string(), String::new()),
            ]
        );
    }

    #[tokio::test]
    async fn admin_key_cannot_probe_internal_connection() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(crate::state::AppState::for_tests(
            Vec::new(),
            Some(dir.path().to_path_buf()),
        ));
        state
            .provider_connections
            .upsert(ProviderConnection {
                id: "conn-local".into(),
                provider: "ollama".into(),
                name: "local".into(),
                enabled: true,
                ..Default::default()
            })
            .unwrap();
        let admin = state
            .api_keys
            .try_create("automation", "admin", None, vec![], vec![], false, false, false, None, None, false, None)
            .unwrap();
        let mut admin_headers = axum::http::HeaderMap::new();
        admin_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {}", admin.key).parse().unwrap(),
        );
        let response = provider_connection_probe(
            State(state.clone()),
            admin_headers,
            Path("conn-local".into()),
            axum::body::Bytes::from(r#"{"chat":true}"#),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
        let token = state.auth.login("CHANGEME").unwrap();
        let mut op_headers = axum::http::HeaderMap::new();
        op_headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let response = provider_connection_probe(
            State(state),
            op_headers,
            Path("conn-local".into()),
            axum::body::Bytes::from(r#"{"chat":false}"#),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
    }

    #[test]
    fn reorder_stamps_priorities_and_refuses_partial_or_stale_lists() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let conn = |id: &str, provider: &str| -> ProviderConnection {
            serde_json::from_value(serde_json::json!({
                "id": id, "provider": provider, "name": id, "enabled": true
            }))
            .unwrap()
        };
        store.upsert(conn("conn-a", "prov")).unwrap();
        store.upsert(conn("conn-x", "other")).unwrap();
        store.upsert(conn("conn-b", "prov")).unwrap();
        store.upsert(conn("conn-c", "prov")).unwrap();
        // Never reordered: no priorities expressed.
        assert!(store.priorities_for("prov").is_empty());

        store
            .reorder("prov", &["conn-c".into(), "conn-a".into(), "conn-b".into()])
            .unwrap();
        let listed: Vec<(String, Option<u32>)> = store
            .list(false)
            .into_iter()
            .map(|c| (c.id, c.priority))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("conn-c".to_string(), Some(1)),
                ("conn-x".to_string(), None),
                ("conn-a".to_string(), Some(2)),
                ("conn-b".to_string(), Some(3)),
            ],
            "provider slots keep their file positions, rows fill in priority order"
        );
        assert_eq!(store.priorities_for("prov").len(), 3);
        // Persisted: a fresh store over the same dir sees the same order.
        let reopened = ProviderConnectionStore::new(dir.path());
        assert_eq!(reopened.list(false)[0].id, "conn-c");
        assert_eq!(reopened.list(false)[0].priority, Some(1));

        // Partial, duplicate, foreign and unknown-provider lists refuse whole.
        assert!(store.reorder("prov", &["conn-a".into()]).is_err());
        assert!(store
            .reorder(
                "prov",
                &["conn-a".into(), "conn-a".into(), "conn-b".into()]
            )
            .is_err());
        assert!(store
            .reorder(
                "prov",
                &["conn-a".into(), "conn-b".into(), "conn-x".into()]
            )
            .is_err());
        assert!(store.reorder("nope", &[]).is_err());
        assert_eq!(store.list(false)[0].id, "conn-c", "refusals change nothing");
    }

    #[test]
    fn the_extras_sidecar_persists_masks_and_drops_on_remove() {
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        store.upsert(ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "conn-1".into(),
            provider: "openai-compatible-gw".into(),
            name: "gw".into(),
            api_key: Some("sk-secret".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: Default::default(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }).unwrap();
        store.set_extras(
            "conn-1",
            ConnectionExtras {
                headers: vec![ConnectionHeader {
                    name: "X-Tenant".into(),
                    value: "acme-secret-token".into(),
                }],
                timeout_ms: Some(45_000),
                probe_model: None,
            },
        )
        .unwrap();

        // An unknown id reads as empty, not as an error.
        assert_eq!(store.extras("nope"), ConnectionExtras::default());
        let listed = store.extras("conn-1");
        assert_eq!(listed.timeout_ms, Some(45_000));

        // The sidecar on disk holds the real value, but the JSON view masks it.
        let raw =
            std::fs::read_to_string(dir.path().join("provider-connection-extras.json")).unwrap();
        assert!(raw.contains("acme-secret-token"));
        let view = extras_json(&listed);
        assert_eq!(view["headers"][0]["value"], "acme••••oken");
        assert_eq!(view["timeoutMs"], 45_000);
        assert!(!view.to_string().contains("acme-secret-token"));

        // Removing the connection drops its extras, so a re-created id cannot
        // inherit them.
        assert!(store.remove("conn-1").unwrap());
        assert_eq!(store.extras("conn-1"), ConnectionExtras::default());
        let raw =
            std::fs::read_to_string(dir.path().join("provider-connection-extras.json")).unwrap();
        assert!(!raw.contains("acme-secret-token"));
    }

    #[test]
    fn extras_persist_preserves_unknown_fields_and_remove_is_not_partial() {
        // Unknown/future fields in the extras map (record level and
        // inside headers[]): a mutation must refuse and leave both
        // files byte-identical, like the sibling stores. Removal is
        // the partial-order hazard: connections persist before extras
        // are dropped, so the refusal must land before the connection
        // is gone. Alias spellings are known, not unknown.
        let dir = tempfile::tempdir().unwrap();
        let connections_path = dir.path().join("provider-connections.json");
        let stored_connections = r#"[{"id":"conn-1","provider":"openai","enabled":true},{"id":"conn-2","provider":"openai","enabled":true},{"id":"conn-3","provider":"openai","enabled":true}]"#;
        std::fs::write(&connections_path, stored_connections).unwrap();
        let extras_path = dir.path().join("provider-connection-extras.json");
        let stored_extras = r#"{"conn-1":{"headers":[{"name":"X-A","value":"v","future_header_field":1}],"timeoutMs":5000,"future_extras_field":2},"conn-2":{"probeModel":"m","another_future_field":3}}"#;
        std::fs::write(&extras_path, stored_extras).unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        assert_eq!(store.extras("conn-1").timeout_ms, Some(5_000));
        assert_eq!(store.extras("conn-2").probe_model.as_deref(), Some("m"));

        let err = store
            .set_extras(
                "conn-2",
                ConnectionExtras {
                    headers: Vec::new(),
                    timeout_ms: Some(9_000),
                    probe_model: None,
                },
            )
            .unwrap_err();
        for label in [
            "future_extras_field",
            "another_future_field",
            "headers.future_header_field",
        ] {
            assert!(err.contains(label), "{label} missing from {err}");
        }
        for alias in ["timeoutMs", "probeModel"] {
            assert!(!err.contains(alias), "alias named unknown: {err}");
        }
        assert_eq!(std::fs::read_to_string(&extras_path).unwrap(), stored_extras);
        assert_eq!(
            store.extras("conn-2").probe_model.as_deref(),
            Some("m"),
            "memory unchanged"
        );

        // Neither remove path may persist the connection removal and
        // only then discover the extras rewrite is refused.
        assert!(store.remove("conn-1").is_err());
        let expected = store.get("conn-1").unwrap();
        assert!(store.remove_if_unchanged(&expected).is_err());
        assert_eq!(
            std::fs::read_to_string(&connections_path).unwrap(),
            stored_connections
        );
        assert_eq!(std::fs::read_to_string(&extras_path).unwrap(), stored_extras);
        assert!(store.get("conn-1").is_some(), "connection survives refusal");
        assert_eq!(store.extras("conn-1").timeout_ms, Some(5_000));

        // Removing a connection with no extras entry never rewrites
        // the sidecar, so unknown fields elsewhere do not block it.
        assert!(store.remove("conn-3").unwrap());
        assert!(store.get("conn-3").is_none());
        assert_eq!(std::fs::read_to_string(&extras_path).unwrap(), stored_extras);

        // An alias-only document is known throughout: it persists.
        let dir = tempfile::tempdir().unwrap();
        let extras_path = dir.path().join("provider-connection-extras.json");
        std::fs::write(
            &extras_path,
            r#"{"conn-1":{"headers":[{"name":"X-A","value":"v"}],"timeoutMs":5000,"probeModel":"m"}}"#,
        )
        .unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        store
            .set_extras(
                "conn-1",
                ConnectionExtras {
                    headers: Vec::new(),
                    timeout_ms: Some(6_000),
                    probe_model: Some("m".into()),
                },
            )
            .unwrap();
        assert_eq!(store.extras("conn-1").timeout_ms, Some(6_000));
        assert!(std::fs::read_to_string(&extras_path)
            .unwrap()
            .contains("\"timeout_ms\": 6000"));
    }

    #[test]
    fn masked_header_values_are_refused_before_they_can_overwrite_a_secret() {
        // Both mask shapes a read can produce: short and first/last-4.
        for masked in ["••••", "acme••••oken"] {
            let headers = vec![ConnectionHeader {
                name: "X-Tenant".into(),
                value: masked.into(),
            }];
            let err = reject_masked_header_values(&headers)
                .expect_err("a masked value must be refused");
            assert!(err.contains("X-Tenant") && err.contains("masked"), "{err}");
        }
        // Real values, blanks, and a stray bullet or three pass.
        for ok in ["acme-secret-token", "", "a•b••c•••d"] {
            let headers = vec![ConnectionHeader {
                name: "X-Tenant".into(),
                value: ok.into(),
            }];
            assert!(reject_masked_header_values(&headers).is_ok(), "{ok:?}");
        }
        // The store refuses too, and the previously stored secret survives.
        let dir = tempfile::tempdir().unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let real = ConnectionExtras {
            headers: vec![ConnectionHeader {
                name: "X-Tenant".into(),
                value: "acme-secret-token".into(),
            }],
            timeout_ms: None,
            probe_model: None,
        };
        store.set_extras("conn-1", real.clone()).unwrap();
        let mut masked = real.clone();
        masked.headers[0].value = "acme••••oken".into();
        assert!(store.set_extras("conn-1", masked).is_err());
        assert_eq!(store.extras("conn-1"), real, "the real secret must survive");
    }

    #[test]
    fn extras_body_accepts_both_shapes_and_rejects_an_injected_header() {
        let bare = parse_extras(br#"[{"name":"X-A","value":"1"}]"#).unwrap();
        assert_eq!(bare.headers.len(), 1);
        assert_eq!(bare.timeout_ms, None);

        let full =
            parse_extras(br#"{"headers":[{"name":"X-A","value":"1"}],"timeoutMs":9000}"#).unwrap();
        assert_eq!(full.timeout_ms, Some(9_000));

        assert!(parse_extras(br#"not json"#).is_err());

        // A CR/LF payload parses but must never pass sanitization: this is the
        // wire-level guard the PUT handler returns 400 with.
        let injected = parse_extras(br#"[{"name":"X-A\r\nX-Inject","value":"1"}]"#);
        assert!(injected.is_ok());
        assert!(sanitize_headers(&injected.unwrap().headers).is_err());
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    fn extras_with(timeout_ms: Option<u64>) -> ConnectionExtras {
        ConnectionExtras {
            headers: Vec::new(),
            timeout_ms,
            probe_model: None,
        }
    }

    #[test]
    fn timeout_override_falls_back_to_the_global_ceiling() {
        assert_eq!(
            effective_timeout_ms(&ConnectionExtras::default(), 30_000),
            30_000
        );
        assert_eq!(
            effective_timeout_ms(&extras_with(Some(0)), 30_000),
            30_000,
            "0 means inherit"
        );
        assert_eq!(
            effective_timeout_ms(&extras_with(Some(120_000)), 30_000),
            120_000,
            "a slow gateway gets its own ceiling"
        );
        assert_eq!(
            effective_timeout_ms(&extras_with(Some(1)), 30_000),
            1_000,
            "a sub-second typo is clamped to a 1s floor"
        );
        assert_eq!(
            effective_timeout_ms(&extras_with(Some(u64::MAX)), 30_000),
            MAX_CONNECTION_TIMEOUT_MS,
            "an unbounded override must not disable the timeout"
        );
        assert_eq!(
            extras_with(Some(u64::MAX)).normalized().timeout_ms,
            Some(MAX_CONNECTION_TIMEOUT_MS),
            "the stored/emitted timeoutMs matches the enforced ceiling"
        );
    }
}

#[cfg(test)]
mod verdict_shape_tests {
    use super::*;

    #[test]
    fn verdict_serializes_the_agreed_contract() {
        let v = ConnectionTestVerdict::ok(123, 2, vec!["m-a".into(), "m-b".into()]).with_chat(
            ChatProbeVerdict {
                ok: true,
                model: "m-a".into(),
                latency_ms: 88,
                detail: "connection ok".into(),
            },
        );
        let encoded = serde_json::to_value(&v).unwrap();
        assert_eq!(encoded["reachable"], true);
        assert_eq!(encoded["latency_ms"], 123);
        assert_eq!(encoded["model_count"], 2);
        assert_eq!(encoded["sample_models"], serde_json::json!(["m-a", "m-b"]));
        assert_eq!(encoded["error"], serde_json::Value::Null);
        assert_eq!(encoded["chat"]["ok"], true);
        assert_eq!(encoded["chat"]["model"], "m-a");
        assert_eq!(encoded["chat"]["latency_ms"], 88);
        assert_eq!(encoded["chat"]["detail"], "connection ok");

        // No chat probe -> the block is absent, not null.
        let bare = ConnectionTestVerdict::ok(5, 0, Vec::new());
        assert!(serde_json::to_value(&bare).unwrap().get("chat").is_none());

        // Unreachable -> error string present, counts zero.
        let down = ConnectionTestVerdict::unreachable(7, "HTTP 401: unauthorized");
        let enc = serde_json::to_value(&down).unwrap();
        assert_eq!(enc["reachable"], false);
        assert_eq!(enc["model_count"], 0);
        assert_eq!(enc["sample_models"], serde_json::json!([]));
        assert_eq!(enc["error"], "HTTP 401: unauthorized");
    }

    #[test]
    fn the_verdict_never_carries_a_credential_field_and_caps_the_sample() {
        // The verdict shape has no field a key could land in: serialize one and
        // confirm no credential-looking key name is present.
        let ids: Vec<String> = (0..40).map(|i| format!("m-{i}")).collect();
        let v = ConnectionTestVerdict::ok(
            3,
            ids.len() as u64,
            ids.into_iter()
                .take(ConnectionTestVerdict::SAMPLE_LIMIT)
                .collect(),
        );
        let text = serde_json::to_string(&v).unwrap();
        for leaky in [
            "api_key",
            "apiKey",
            "authorization",
            "x-api-key",
            "proxy_password",
        ] {
            assert!(!text.to_ascii_lowercase().contains(leaky), "{text}");
        }
        assert_eq!(v.sample_models.len(), ConnectionTestVerdict::SAMPLE_LIMIT);

        // The unreachable branch is the same shape, minus the counts.
        let down = ConnectionTestVerdict::unreachable(3, "HTTP 401: unauthorized");
        let text = serde_json::to_string(&down).unwrap();
        assert!(!text.to_ascii_lowercase().contains("api_key"), "{text}");
    }

    #[test]
    fn error_snippets_are_clipped_to_a_single_short_line() {
        let body: String = std::iter::repeat('a').take(500).collect();
        let clipped = clip(&format!("<html>\n{body}</html>"), 200);
        assert!(!clipped.contains('\n'), "{clipped}");
        assert!(clipped.len() <= 200, "{clipped}");
    }

    #[test]
    fn the_models_listing_is_read_out_of_the_three_wire_shapes() {
        let openai = serde_json::json!({"data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"}]});
        assert_eq!(
            model_ids_from_listing(&openai),
            vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()]
        );

        let gemini = serde_json::json!({"models":[{"name":"models/gemini-1.5"}]});
        assert_eq!(
            model_ids_from_listing(&gemini),
            vec!["gemini-1.5".to_string()]
        );

        let bare = serde_json::json!([{"id":"m-1"}]);
        assert_eq!(model_ids_from_listing(&bare), vec!["m-1".to_string()]);

        // A body that is not a listing reads as zero models rather than panicking.
        assert!(model_ids_from_listing(&serde_json::json!({"error":"nope"})).is_empty());
    }
}

#[cfg(test)]
mod base_url_validation_tests {
    use super::*;

    #[test]
    fn token_url_errors_name_token_url_not_base_url() {
        for bad in [
            "",
            "file:///etc/passwd",
            "https://user:pass@api.example.com/token",
        ] {
            let e = validate_token_url(bad, SsrfPolicy::PublicOnly).unwrap_err();
            assert!(
                e.starts_with("tokenUrl"),
                "{bad:?} error must name tokenUrl: {e}"
            );
        }
        let e =
            validate_token_url("http://127.0.0.1:8080/token", SsrfPolicy::PublicOnly).unwrap_err();
        assert!(e.starts_with("tokenUrl host"), "{e}");
        assert!(e.contains("allowInternalTokenUrl"), "{e}");
    }

    #[test]
    fn base_url_must_be_http_or_https_with_no_cr_lf() {
        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "data:text/plain,x",
            "ftp://gw.example/v1",
            "javascript:alert(1)",
            "https://gw.example\r\n/v1",
            "https://gw.example\n/v1",
            "/relative/path",
        ] {
            let r = validate_base_url(bad, SsrfPolicy::PublicOnly);
            assert!(r.is_err(), "{bad:?} must be rejected (got {r:?})");
        }
    }

    #[test]
    fn base_url_rejects_internal_hosts_unless_internal_is_allowed() {
        for bad in [
            "http://localhost/v1",
            "http://LOCALHOST:8080/v1",
            "http://127.0.0.1:8000/v1",
            "http://127.1.2.3/v1",
            "http://0.0.0.0/v1",
            "http://10.0.0.5/v1",
            "http://172.16.0.1/v1",
            "http://172.31.255.254/v1",
            "http://192.168.1.10:1234/v1",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/v1",
            "http://[fe80::1]/v1",
            "http://[fc00::1]/v1",
            "http://[::ffff:127.0.0.1]/v1",
            "http://2130706433/v1", // 127.0.0.1 as a bare integer
            "http://gw.internal/v1",
            "http://metadata.google.internal/",
            "http://metadata.google/",
            "http://ollama/v1",
            "http://nas.lan/v1",
            "http://box.home/v1",
            "http://gw.corp/v1",
            "http://host.localdomain/v1",
            "http://[64:ff9b::7f00:1]/v1",
            "http://[64:ff9b::a9fe:a9fe]/v1",
            "http://[2002:7f00:1::]/v1",
            "http://[2001:0:7f00:1::]/v1",
            "http://[2001:db8::1]/v1",
            "http://[fec0::1]/v1",
            "http://[fd00::1]/v1",
            "http://[ff02::1]/v1",
            "http://[::]/v1",
        ] {
            let r = validate_base_url(bad, SsrfPolicy::PublicOnly);
            assert!(
                r.is_err(),
                "{bad:?} must be rejected as internal (got {r:?})"
            );
        }

        // Not internal: ordinary public hosts and the ranges just outside the
        // private blocks.
        for ok in [
            "https://api.openai.com/v1",
            "https://openrouter.ai/api/v1",
            "http://172.32.0.1/v1",
            "http://192.169.0.1/v1",
            "http://8.8.8.8/v1",
            "http://gateway.example.com/v1",
            // Dotless public IPv6 literals: judged as addresses, not
            // rejected as single-label internal names.
            "https://[2606:4700:4700::1111]/v1",
            "https://[2001:4860:4860::8888]/v1",
        ] {
            let r = validate_base_url(ok, SsrfPolicy::PublicOnly);
            assert!(r.is_ok(), "{ok:?} must be accepted (got {r:?})");
        }

        // AllowInternal lifts exactly the host rule: internal hosts pass, but
        // the scheme and control-char rules still hold.
        assert!(
            validate_base_url("http://192.168.1.10:8000/v1", SsrfPolicy::AllowInternal).is_ok()
        );
        assert!(validate_base_url("http://localhost:11434/v1", SsrfPolicy::AllowInternal).is_ok());
        assert!(validate_base_url("http://[::1]/v1", SsrfPolicy::AllowInternal).is_ok());
        for bad in ["file:///etc/passwd", "https://gw.example\r\n/v1"] {
            assert!(
                validate_base_url(bad, SsrfPolicy::AllowInternal).is_err(),
                "{bad:?} must still be rejected"
            );
        }
    }

    #[test]
    fn base_url_rejects_smuggled_spellings() {
        for bad in [
            "https://api.example.com@evil.example/v1",
            "https://user:pass@api.example.com/v1",
            "https://api.example.com/v1#@evil.example/",
            "https://api.example.com/v1#fragment",
            "https://api.example.com /v1",
            "https://api .example.com/v1",
            "http://localhost./v1",
            "http://printer.local/v1",
            "http://router.home.arpa/v1",
            "http://100.64.0.1/v1",
            "http://198.18.0.1/v1",
            "http://192.0.2.1/v1",
            "http://0x7f000001/v1",
            "http://0x7f.1/v1",
            "http://0177.0.0.1/v1",
            "http://127.1/v1",
            "https://%31%32%37.0.0.1/v1",
        ] {
            for policy in [SsrfPolicy::PublicOnly, SsrfPolicy::AllowInternal] {
                if policy == SsrfPolicy::AllowInternal
                    && (bad.contains("localhost")
                        || bad.contains(".local")
                        || bad.contains("home.arpa")
                        || bad.contains("100.64")
                        || bad.contains("198.18")
                        || bad.contains("192.0.2")
                        || bad.contains("0x")
                        || bad.contains("0177")
                        || bad.contains("127.1")
                        || bad.contains('%'))
                {
                    continue;
                }
                let r = validate_base_url(bad, policy);
                assert!(r.is_err(), "{bad:?} must be rejected under {policy:?} (got {r:?})");
            }
        }
        assert!(validate_base_url("https://api.example.com/v1?x=1", SsrfPolicy::PublicOnly).is_ok());
    }

    #[test]
    fn proxy_url_is_validated_and_resolves_to_one_egress_per_account() {
        assert_eq!(validate_proxy_url_of(None).unwrap(), None);
        assert_eq!(
            validate_proxy_url_of(Some("   ")).unwrap(),
            None,
            "blank means direct"
        );
        assert_eq!(
            validate_proxy_url_of(Some("  http://127.0.0.1:3128 ")).unwrap(),
            Some("http://127.0.0.1:3128".into())
        );
        assert_eq!(
            validate_proxy_url_of(Some("socks5h://[::1]:1080")).unwrap(),
            Some("socks5h://[::1]:1080".into())
        );
        // No default SOCKS port, wrong scheme, or a CR/LF are all refused.
        assert!(validate_proxy_url_of(Some("socks5://127.0.0.1")).is_err());
        assert!(validate_proxy_url_of(Some("ftp://127.0.0.1:21")).is_err());
        assert!(validate_proxy_url_of(Some("http://p\r\nX:3128")).is_err());

        // A validated proxy lands on the connection and resolves to the matching
        // tunnel (one proxy per account), without leaking its password.
        let mut conn = ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "p".into(),
            provider: "openai".into(),
            name: "p".into(),
            api_key: None,
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: Default::default(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        };
        assert!(egress_for(&conn).is_direct());
        conn.proxy_url = validate_proxy_url_of(Some("socks5h://user:pass@127.0.0.1:1080")).unwrap();
        let egress = egress_for(&conn);
        assert!(!egress.is_direct());
        assert!(!format!("{egress:?}").contains("pass"), "{egress:?}");
    }
}

#[cfg(test)]
mod secret_file_permission_tests {
    #[cfg(unix)]
    #[test]
    fn credentials_are_written_without_world_read() {
        use std::os::unix::fs::PermissionsExt;

        // Unique per run: a pid-named shared dir lets a stale or
        // concurrent run's files leak into this test.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();

        let store = super::ProviderConnectionStore::new(&dir);
        store.upsert(super::ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "c".into(),
            provider: "openai".into(),
            name: "OpenAI".into(),
            api_key: Some("sk-secret".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url: None,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: Default::default(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        })
        .unwrap();

        let mode = std::fs::metadata(dir.join("provider-connections.json"))
            .unwrap()
            .permissions()
            .mode();
        let world = mode & 0o077;
        assert_eq!(
            world, 0,
            "credentials file must not be group/world readable (mode {:o})",
            mode
        );
    }
}

#[cfg(test)]

#[cfg(test)]
mod allow_internal_tests {
    use super::*;

    #[test]
    fn none_never_grandfathers_internal_and_token_flag_is_separate() {
        let mut conn = ProviderConnection {
            id: "c1".into(),
            provider: "ollama".into(),
            base_url: Some("http://127.0.0.1:11434/v1".into()),
            ..Default::default()
        };
        assert!(!conn.allow_internal_effective());
        conn.allow_internal = Some(true);
        assert!(conn.allow_internal_effective());
        assert!(matches!(conn.token_ssrf_policy(), SsrfPolicy::PublicOnly));
        conn.allow_internal_token_url = true;
        assert!(matches!(conn.token_ssrf_policy(), SsrfPolicy::AllowInternal));
    }

    #[test]
    fn salvaged_connections_survive_double_construction_and_restart() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            r#"[{"id":"good","provider":"openai","api_key":"sk-good","enabled":true},{"id":"bad","provider":"openai","oauth":{"access_token":12345}},{"id":"good","provider":"openai","api_key":"sk-dupe","enabled":true}]"#,
        )
        .unwrap();
        let throwaway = ProviderConnectionStore::new(dir.path());
        assert_eq!(throwaway.all_unmasked().len(), 1);
        drop(throwaway);
        let live = ProviderConnectionStore::new(dir.path());
        assert_eq!(live.all_unmasked().len(), 1);
        assert_eq!(live.all_unmasked()[0].id, "good");
        drop(live);
        let restarted = ProviderConnectionStore::new(dir.path());
        assert_eq!(restarted.all_unmasked().len(), 1);
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .contains(".corrupt-")));
    }

    #[test]
    fn legacy_internal_record_is_disabled_without_explicit_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            r#"[{"id":"c1","provider":"ollama","base_url":"http://127.0.0.1:11434/v1","enabled":true}]"#,
        )
        .unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let conn = store.get("c1").unwrap();
        assert!(!conn.allow_internal_effective());
        assert!(conn.allow_internal_inferred);
        assert!(!conn.enabled);
        let text = std::fs::read_to_string(dir.path().join("provider-connections.json")).unwrap();
        assert!(text.contains("allow_internal_inferred"), "{text}");
    }

    #[test]
    fn previously_inferred_opt_in_is_revoked_but_explicit_opt_in_survives() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            r#"[{"id":"inferred","provider":"ollama","base_url":"http://127.0.0.1:11434/v1","enabled":true,"allow_internal":true,"allow_internal_inferred":true},{"id":"explicit","provider":"ollama","base_url":"http://127.0.0.1:11435/v1","enabled":true,"allow_internal":true}]"#,
        )
        .unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let inferred = store.get("inferred").unwrap();
        assert!(!inferred.allow_internal_effective());
        assert!(!inferred.enabled);
        let explicit = store.get("explicit").unwrap();
        assert!(explicit.allow_internal_effective());
        assert!(explicit.enabled);
    }

    #[test]
    fn boot_rewrites_preserve_unknown_fields_instead_of_dropping_them() {
        // Inferred-opt-in revocation: in-memory fail-closed, but the
        // boot rewrite must not drop unknown/future fields (top-level
        // or oauth.*) the way an unguarded serialize would.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-connections.json");
        let stored = r#"[{"id":"legacy","provider":"ollama","base_url":"http://127.0.0.1:11434/v1","enabled":true,"future_field":123,"oauth":{"future_oauth_field":"keep-me"}}]"#;
        std::fs::write(&path, stored).unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let conn = store.get("legacy").unwrap();
        assert!(!conn.allow_internal_effective());
        assert!(!conn.enabled);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
        drop(store);

        // Stray-demo cleanup sibling: same guard, same preservation.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-connections.json");
        let stored = r#"[{"id":"stray","provider":"openai-compatible-ew","name":"EW","base_url":"https://api.fortytwo.network/v1","enabled":true},{"id":"real","provider":"openai","enabled":true,"future_field":123}]"#;
        std::fs::write(&path, stored).unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        assert!(store.get("stray").is_none());
        assert!(store.get("real").is_some());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);
    }

    #[test]
    fn blank_connection_fields_normalize_on_load_and_reload_without_rewriting_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-connections.json");
        let stored = r#"[{"id":"blank","provider":"openai","enabled":true,"future_field":123,"custom_kind":" ","api_key":" ","base_url":"","api_type":"\t","chat_path":"  ","account_id":"","proxy_url":" ","search_provider":"\t","oauth":{"access_token":"  ","refresh_token":"","id_token":"\t","project_id":" ","expires_at":42,"provider_specific_data":{"projectId":"proj-meta"}}},{"id":"real","provider":"ew","enabled":true,"custom_kind":"openai","api_key":" sk-real ","base_url":"https://upstream.test/v1","api_type":"responses","chat_path":"/chat","account_id":"acct-1","proxy_url":" http://127.0.0.1:7890 ","search_provider":" tavily ","oauth":{"access_token":" tok-real ","refresh_token":"tok-refresh","id_token":"tok-id","project_id":"proj-1"}}]"#;
        std::fs::write(&path, stored).unwrap();
        let store = ProviderConnectionStore::new(dir.path());
        let blank = store.get("blank").unwrap();
        // Sibling blanks clear like apply_connection, so none of them
        // reads as a credential or shadows a registry/fallback value.
        assert!(blank.custom_kind.is_none());
        assert!(blank.api_key.is_none());
        assert!(blank.base_url.is_none());
        assert!(blank.api_type.is_none());
        assert!(blank.chat_path.is_none());
        assert!(blank.account_id.is_none());
        assert!(blank.proxy_url.is_none());
        assert!(blank.search_provider.is_none());
        assert!(blank.oauth.access_token.is_none());
        assert!(blank.oauth.refresh_token.is_none());
        assert!(blank.oauth.id_token.is_none());
        assert!(blank.oauth.project_id.is_none());
        // Only blanks clear: expiry/metadata survive, so the metadata
        // project fallback the blank project_id shadowed is reachable.
        assert_eq!(blank.oauth.expires_at, Some(42));
        assert_eq!(
            blank.oauth.metadata_str("projectId"),
            Some("proj-meta")
        );
        // Non-blank values are preserved verbatim, never trimmed.
        let real = store.get("real").unwrap();
        assert_eq!(real.custom_kind.as_deref(), Some("openai"));
        assert_eq!(real.api_key.as_deref(), Some(" sk-real "));
        assert_eq!(real.base_url.as_deref(), Some("https://upstream.test/v1"));
        assert_eq!(real.api_type.as_deref(), Some("responses"));
        assert_eq!(real.chat_path.as_deref(), Some("/chat"));
        assert_eq!(real.account_id.as_deref(), Some("acct-1"));
        assert_eq!(real.proxy_url.as_deref(), Some(" http://127.0.0.1:7890 "));
        assert_eq!(real.search_provider.as_deref(), Some(" tavily "));
        assert_eq!(real.oauth.access_token.as_deref(), Some(" tok-real "));
        assert_eq!(real.oauth.refresh_token.as_deref(), Some("tok-refresh"));
        assert_eq!(real.oauth.id_token.as_deref(), Some("tok-id"));
        assert_eq!(real.oauth.project_id.as_deref(), Some("proj-1"));
        // Load normalization is in-memory only: the file (including
        // the unknown future field a boot rewrite would drop) is
        // byte-identical until a guarded persist.
        assert_eq!(std::fs::read_to_string(&path).unwrap(), stored);

        // Restore/import reload normalizes the same way.
        std::fs::write(
            &path,
            r#"[{"id":"restored","provider":"openai","enabled":true,"custom_kind":"","api_key":"","base_url":" ","api_type":"","chat_path":" ","account_id":"\t","proxy_url":"","search_provider":" ","oauth":{"access_token":"","refresh_token":" ","project_id":""}}]"#,
        )
        .unwrap();
        store.reload();
        let restored = store.get("restored").unwrap();
        assert!(restored.custom_kind.is_none());
        assert!(restored.api_key.is_none());
        assert!(restored.base_url.is_none());
        assert!(restored.api_type.is_none());
        assert!(restored.chat_path.is_none());
        assert!(restored.account_id.is_none());
        assert!(restored.proxy_url.is_none());
        assert!(restored.search_provider.is_none());
        assert!(restored.oauth.access_token.is_none());
        assert!(restored.oauth.refresh_token.is_none());
        assert!(restored.oauth.project_id.is_none());
    }

    #[test]
    fn dial_resolution_must_be_all_public() {
        let public: std::net::SocketAddr = "93.184.216.34:443".parse().unwrap();
        let private: std::net::SocketAddr = "192.168.1.10:443".parse().unwrap();
        assert!(resolved_addrs_are_public(&[public]));
        assert!(!resolved_addrs_are_public(&[public, private]));
        assert!(!resolved_addrs_are_public(&[]));
    }
}

mod connection_serialization_tests {
    use super::ProviderConnection;

    fn sample(proxy_url: Option<String>) -> ProviderConnection {
        ProviderConnection {
            free_lane_account: false,
            custom_kind: None,
            oauth: Default::default(),
            id: "conn-1".into(),
            provider: "opencode-zen".into(),
            name: "zen account".into(),
            api_key: Some("sk-secret".into()),
            base_url: None,
            api_type: None,
            force_responses_upstream: None,
            chat_path: None,
            search_provider: None,
            account_id: None,
            proxy_url,
            model_list: Vec::new(),
            synced_models: Vec::new(),
            model_metadata: Default::default(),
            synced_at_ms: 0,
            hidden_models: Vec::new(),
            enabled: true,
            priority: None,
            created_at_ms: 0,
            requires_plain_string_content: false,
            allow_internal: None,
            allow_internal_inferred: false,
            allow_internal_token_url: false,
        }
    }

    #[test]
    fn fresh_data_dir_starts_with_zero_connections() {
        // Nothing seeds demo/default connections: a brand-new install
        // has no provider accounts until the operator adds one.
        let dir = tempfile::tempdir().unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        assert!(store.all_unmasked().is_empty());
        assert!(!dir.path().join("provider-connections.json").exists());
    }

    #[test]
    fn stray_inert_ew_demo_row_is_cleaned_up_but_configured_ew_survives() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("provider-connections.json");
        std::fs::write(
            &path,
            r#"[
              {"id":"stray","provider":"openai-compatible-ew","name":"EW",
               "base_url":"https://api.fortytwo.network/v1","enabled":true},
              {"id":"real","provider":"openai-compatible-ew","name":"EW",
               "base_url":"https://api.fortytwo.network/v1","enabled":true,
               "api_key":"sk-real"},
              {"id":"mine","provider":"openai-compatible-mine","name":"Mine",
               "base_url":"https://api.fortytwo.network/v1","enabled":true}
            ]"#,
        )
        .unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        let ids: Vec<String> = store
            .all_unmasked()
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(ids, ["real", "mine"]);
        // The cleanup is persisted, not just in memory.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("\"stray\""), "{on_disk}");
        assert!(on_disk.contains("\"real\""), "{on_disk}");
    }

    /// A file written before the field existed must load with `None`, and the
    /// next rewrite must not resurrect or corrupt it: old installs migrate in
    /// place because every field is `serde(default)`.
    #[test]
    fn a_connection_file_without_proxy_url_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("provider-connections.json"),
            r#"[{"id":"conn-1","provider":"opencode-zen","name":"zen","api_key":"sk-secret","enabled":true}]"#,
        )
        .unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        let connections = store.all_unmasked();
        assert_eq!(connections.len(), 1);
        assert_eq!(connections[0].proxy_url, None);
        assert_eq!(connections[0].model_list, Vec::<String>::new());
        assert_eq!(connections[0].hidden_models, Vec::<String>::new());
        // A rewrite preserves the rest of the row and keeps the field absent.
        store.upsert(connections[0].clone()).unwrap();
        let reloaded = super::ProviderConnectionStore::new(dir.path());
        assert_eq!(reloaded.all_unmasked()[0].proxy_url, None);
        assert_eq!(
            reloaded.all_unmasked()[0].api_key.as_deref(),
            Some("sk-secret")
        );
    }

    /// The optional proxy survives a JSON round-trip (both key spellings) so
    /// hand-editing the store cannot silently drop the egress.
    #[test]
    fn proxy_url_round_trips_and_accepts_the_camel_case_alias() {
        let encoded = serde_json::to_value(sample(Some("http://127.0.0.1:7890".into()))).unwrap();
        assert_eq!(encoded["proxy_url"], "http://127.0.0.1:7890");
        let decoded: ProviderConnection = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.proxy_url.as_deref(), Some("http://127.0.0.1:7890"));

        let camel: ProviderConnection = serde_json::from_value(
            serde_json::json!({"id":"c","provider":"opencode-zen","proxyUrl":"socks5://p:1080"}),
        )
        .unwrap();
        assert_eq!(camel.proxy_url.as_deref(), Some("socks5://p:1080"));

        // Absent means direct egress; serializing a direct connection omits the key.
        let direct = serde_json::to_value(sample(None)).unwrap();
        assert!(
            direct.get("proxy_url").is_none(),
            "direct egress must stay implicit"
        );
    }

    #[test]
    fn persistence_failure_is_reported_not_claimed_as_success() {
        // Data dir path is a regular file: every write under it fails.
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "x").unwrap();
        let store = super::ProviderConnectionStore::new(&blocker);
        let err = store.upsert(sample(None)).unwrap_err();
        assert!(err.contains("persist"), "{err}");
        assert!(store.all_unmasked().is_empty(), "failed write must not enter memory");
        assert!(store
            .set_extras("conn-1", super::ConnectionExtras::default())
            .is_err());
    }

    #[test]
    fn oauth_rotation_reports_when_it_did_not_reach_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        store.upsert(sample(None)).unwrap();
        // Replace the store file with a directory so the atomic rename fails.
        let path = dir.path().join("provider-connections.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        let oauth = crate::oauth::OAuthCredentials {
            access_token: Some("rotated".into()),
            ..Default::default()
        };
        assert!(store.update_oauth("conn-1", oauth).is_err());
        // Rotated token stays live in memory, but the error says it is not durable.
        assert_eq!(
            store.get("conn-1").unwrap().oauth.access_token.as_deref(),
            Some("rotated")
        );
        assert!(store.update_project("conn-1", "proj".into()).is_err());
        assert!(store.remove("conn-1").is_err());
    }

    #[test]
    fn oauth_rotation_clears_blank_tokens_and_keeps_project_binding() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        let mut conn = sample(None);
        conn.oauth.project_id = Some("proj-1".into());
        store.upsert(conn).unwrap();
        // A blank reaching update_oauth is an explicit clear (the
        // token-response layer preserves stored refresh on a blank
        // rotation before this point); none may persist as a stored
        // credential.
        let blank = crate::oauth::OAuthCredentials {
            access_token: Some("  ".into()),
            refresh_token: Some("".into()),
            id_token: Some("\t".into()),
            ..Default::default()
        };
        assert!(store.update_oauth("conn-1", blank).unwrap());
        let stored = store.get("conn-1").unwrap();
        assert!(stored.oauth.access_token.is_none());
        assert!(stored.oauth.refresh_token.is_none());
        assert!(stored.oauth.id_token.is_none());
        assert_eq!(stored.oauth.project_id.as_deref(), Some("proj-1"));
        // The cleared shape is what reached disk, not just memory.
        let reloaded = super::ProviderConnectionStore::new(dir.path());
        let restored = reloaded.get("conn-1").unwrap();
        assert!(restored.oauth.access_token.is_none());
        assert!(restored.oauth.refresh_token.is_none());
        assert_eq!(restored.oauth.project_id.as_deref(), Some("proj-1"));
        // Non-blank rotated values are preserved verbatim.
        let real = crate::oauth::OAuthCredentials {
            access_token: Some(" tok-real ".into()),
            refresh_token: Some("tok-refresh".into()),
            ..Default::default()
        };
        assert!(store.update_oauth("conn-1", real).unwrap());
        let stored = store.get("conn-1").unwrap();
        assert_eq!(stored.oauth.access_token.as_deref(), Some(" tok-real "));
        assert_eq!(stored.oauth.refresh_token.as_deref(), Some("tok-refresh"));
    }

    #[test]
    fn update_project_clears_blank_and_keeps_non_blank_verbatim() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        let mut conn = sample(None);
        conn.oauth.project_id = Some("proj-1".into());
        store.upsert(conn).unwrap();
        // Blank clears like load/apply, in the returned clone, in
        // memory, and on disk; it never stores Some("").
        for blank in ["", "  ", "\t"] {
            let returned = store
                .update_project("conn-1", blank.into())
                .unwrap()
                .unwrap();
            assert!(returned.project_id.is_none(), "blank {blank:?}");
            assert!(store.get("conn-1").unwrap().oauth.project_id.is_none());
            let reloaded = super::ProviderConnectionStore::new(dir.path());
            assert!(reloaded.get("conn-1").unwrap().oauth.project_id.is_none());
            // Restore a binding so the next blank has something to clear.
            store.update_project("conn-1", "proj-1".into()).unwrap();
        }
        // Non-blank is preserved verbatim, never trimmed.
        let returned = store
            .update_project("conn-1", " proj-2 ".into())
            .unwrap()
            .unwrap();
        assert_eq!(returned.project_id.as_deref(), Some(" proj-2 "));
        assert_eq!(
            store.get("conn-1").unwrap().oauth.project_id.as_deref(),
            Some(" proj-2 ")
        );
        // Unknown connection is still Ok(None), blank or not.
        assert!(store.update_project("nope", "".into()).unwrap().is_none());
    }

    #[test]
    fn oauth_rotation_preserves_current_provider_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::ProviderConnectionStore::new(dir.path());
        let mut conn = sample(None);
        conn.oauth.provider_specific_data = Some(serde_json::json!({
            "tokenUrl": "https://new.example/token",
            "clientSecret": "rotated-secret",
        }));
        store.upsert(conn).unwrap();
        // A refresh that started before the operator rotated the
        // client secret writes back its stale snapshot metadata.
        let oauth = crate::oauth::OAuthCredentials {
            access_token: Some("rotated".into()),
            provider_specific_data: Some(serde_json::json!({
                "tokenUrl": "https://old.example/token",
                "clientSecret": "stale-secret",
            })),
            ..Default::default()
        };
        assert!(store.update_oauth("conn-1", oauth).unwrap());
        let stored = store.get("conn-1").unwrap();
        assert_eq!(stored.oauth.access_token.as_deref(), Some("rotated"));
        assert_eq!(
            stored.oauth.provider_specific_data,
            Some(serde_json::json!({
                "tokenUrl": "https://new.example/token",
                "clientSecret": "rotated-secret",
            })),
            "token rotation must not resurrect stale client configuration"
        );
    }
}

#[cfg(test)]
mod batch_visibility_tests {
    use super::*;

    fn conn(id: &str, provider: &str, hidden: &[&str]) -> ProviderConnection {
        ProviderConnection {
            free_lane_account: false,
            id: id.to_string(),
            provider: provider.to_string(),
            hidden_models: hidden.iter().map(|m| m.to_string()).collect(),
            enabled: true,
            ..Default::default()
        }
    }

    fn store(dir: &std::path::Path) -> ProviderConnectionStore {
        let store = ProviderConnectionStore::new(dir);
        store.upsert(conn("a1", "alpha", &["keep"])).unwrap();
        store.upsert(conn("a2", "alpha", &[])).unwrap();
        store.upsert(conn("b1", "beta", &["m1"])).unwrap();
        store
    }

    #[test]
    fn hide_and_show_across_connections_with_counts() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let models = vec!["m1".to_string(), "m2".to_string()];
        let outcomes = store
            .batch_models_visibility(
                true,
                &models,
                &BatchVisibilitySelector::Connections(vec!["a1".into(), "a2".into()]),
            )
            .unwrap();
        assert_eq!(outcomes.len(), 2);
        assert_eq!(outcomes[0].hidden_models, ["keep", "m1", "m2"]);
        assert_eq!(outcomes[0].entries_changed, 2);
        assert_eq!(outcomes[1].entries_changed, 2);
        // Idempotent repeat: zero changed, order preserved.
        let outcomes = store
            .batch_models_visibility(true, &models, &BatchVisibilitySelector::Provider("alpha".into()))
            .unwrap();
        assert!(outcomes.iter().all(|o| o.entries_changed == 0));
        // Show removes only the requested models, provider-wide.
        let outcomes = store
            .batch_models_visibility(
                false,
                &["m1".to_string()],
                &BatchVisibilitySelector::Provider("alpha".into()),
            )
            .unwrap();
        assert_eq!(outcomes[0].hidden_models, ["keep", "m2"]);
        assert_eq!(outcomes[1].hidden_models, ["m2"]);
        // Persisted: a fresh store over the same dir sees it.
        let reloaded = ProviderConnectionStore::new(dir.path());
        assert_eq!(reloaded.get("a1").unwrap().hidden_models, ["keep", "m2"]);
        assert_eq!(reloaded.get("b1").unwrap().hidden_models, ["m1"], "beta untouched");
    }

    #[test]
    fn unknown_connection_or_provider_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let models = vec!["m9".to_string()];
        let error = store
            .batch_models_visibility(
                true,
                &models,
                &BatchVisibilitySelector::Connections(vec!["a1".into(), "ghost".into()]),
            )
            .unwrap_err();
        assert_eq!(error, BatchVisibilityError::UnknownConnection("ghost".into()));
        assert_eq!(store.get("a1").unwrap().hidden_models, ["keep"], "no partial write");
        let error = store
            .batch_models_visibility(true, &models, &BatchVisibilitySelector::Provider("nope".into()))
            .unwrap_err();
        assert_eq!(error, BatchVisibilityError::NoProviderConnections("nope".into()));
        // All selector covers every stored connection.
        let outcomes = store
            .batch_models_visibility(true, &models, &BatchVisibilitySelector::All)
            .unwrap();
        assert_eq!(outcomes.len(), 3);
        assert!(outcomes.iter().all(|o| o.hidden_models.contains(&"m9".to_string())));
    }
}

#[cfg(test)]
mod extras_duplicate_alias_tests {
    use super::ConnectionExtras;

    #[test]
    fn duplicate_alias_spellings_first_non_null_wins() {
        let extras: ConnectionExtras = serde_json::from_str(
            r#"{"timeout_ms":null,"timeoutMs":5000,"probeModel":null,"probe_model":"m1",
                "headers":null,"headers":[{"name":"x-a","value":"v"}]}"#,
        )
        .unwrap();
        assert_eq!(extras.timeout_ms, Some(5000));
        assert_eq!(extras.probe_model.as_deref(), Some("m1"));
        assert_eq!(extras.headers.len(), 1);
        let extras: ConnectionExtras =
            serde_json::from_str(r#"{"timeoutMs":7000,"timeout_ms":9000}"#).unwrap();
        assert_eq!(extras.timeout_ms, Some(7000), "first non-null wins");
        assert!(serde_json::from_str::<ConnectionExtras>(r#"{"timeoutMs":"soon"}"#).is_err());
        // The map shape backup restore validates whole-document:
        let map: std::collections::HashMap<String, ConnectionExtras> = serde_json::from_str(
            r#"{"c1":{"timeout_ms":null,"timeoutMs":5000}}"#,
        )
        .unwrap();
        assert_eq!(map["c1"].timeout_ms, Some(5000));
    }
}
