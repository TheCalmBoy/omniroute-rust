//! Managed OAuth credentials and serialized token refresh.
//!
//! Codex and Antigravity keep their built-in token endpoints (protocols
//! ported from OmniRoute's tokenRefresh/providers/codex.ts and
//! src/lib/oauth/providers/antigravity.ts; never open the npm data
//! directory). Any other connection becomes refreshable by storing a
//! refresh token plus `oauth.providerSpecificData` metadata:
//! `tokenUrl` (required), `clientId`, `clientSecret`, `scope`,
//! `audience`, `tokenAuthMethod` (`body` default, or `basic` for
//! HTTP Basic client auth), `refreshSkewMs` (refresh this early before
//! expiry, default 60s) and `refreshParams` (extra form fields).
//! Refresh is single-flight per account, happens before expiry and
//! once after a 401 rejection, persists rotated tokens through
//! `update_oauth`, and surfaces failures instead of retry-looping or
//! silently locking the account out. Secrets are never logged.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use crate::errors::ApiError;
use crate::state::AppState;
use std::sync::Arc;

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthCredentials {
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "accessToken")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "refreshToken")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "idToken")]
    pub id_token: Option<String>,
    /// Unix epoch milliseconds (not a relative duration).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "expiresAt")]
    pub expires_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "projectId")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "providerSpecificData")]
    pub provider_specific_data: Option<Value>,
}

// Debug must never disclose bearer tokens, refresh tokens or arbitrary metadata.
impl std::fmt::Debug for OAuthCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthCredentials")
            .field("has_access_token", &self.access_token.is_some())
            .field("has_refresh_token", &self.refresh_token.is_some())
            .field("expires_at", &self.expires_at).finish_non_exhaustive()
    }
}

impl OAuthCredentials {
    pub fn redact(&mut self) {
        self.access_token = self.access_token.as_ref().map(|_| "[redacted]".into());
        self.refresh_token = self.refresh_token.as_ref().map(|_| "[redacted]".into());
        self.id_token = self.id_token.as_ref().map(|_| "[redacted]".into());
        self.provider_specific_data = None;
    }

    pub fn metadata_str(&self, key: &str) -> Option<&str> {
        self.provider_specific_data.as_ref()?.get(key)?.as_str().filter(|s| !s.trim().is_empty())
    }

    /// First present metadata string among `keys` (camelCase and
    /// snake_case spellings both occur in stored connection files).
    pub fn metadata_str_any(&self, keys: &[&str]) -> Option<&str> {
        keys.iter().find_map(|key| self.metadata_str(key))
    }

    /// Configured token endpoint, if any.
    pub fn token_url(&self) -> Option<&str> {
        self.metadata_str_any(&["tokenUrl", "token_url", "tokenEndpoint"])
    }
}

/// Whether this connection authenticates with OAuth at all: a stored
/// token plus either a built-in subscription provider or an explicit
/// token endpoint in its metadata.
pub fn has_oauth_credential(
    conn: &crate::server::providers_admin::ProviderConnection,
) -> bool {
    has_oauth_token(&conn.oauth)
        && (is_subscription_provider(&conn.provider)
            || conn.oauth.token_url().is_some())
}

/// A stored access or refresh token (blank strings count as absent).
pub fn has_oauth_token(oauth: &OAuthCredentials) -> bool {
    oauth
        .access_token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty())
        || oauth
            .refresh_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
}

/// Credential-requirement shape for a generic (non-subscription) OAuth
/// connection. HTTP Basic client auth at the token endpoint needs both
/// halves of the client pair in the connection metadata — no
/// environment fallback exists for generic providers — so a `basic`
/// connection missing either half can never refresh and is refused
/// where it is validated instead of failing at first expiry.
#[allow(clippy::result_large_err)]
pub fn validate_generic_oauth_shape(
    conn: &crate::server::providers_admin::ProviderConnection,
) -> Result<(), ApiError> {
    if is_subscription_provider(&conn.provider)
        || !has_oauth_token(&conn.oauth)
        || conn.oauth.token_url().is_none()
    {
        return Ok(());
    }
    let basic = matches!(
        conn.oauth
            .metadata_str_any(&["tokenAuthMethod", "token_auth_method"])
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("basic") | Some("client_secret_basic")
    );
    if !basic {
        return Ok(());
    }
    let mut missing: Vec<&str> = Vec::new();
    if conn
        .oauth
        .metadata_str_any(&["clientId", "client_id"])
        .is_none()
    {
        missing.push("clientId");
    }
    if conn
        .oauth
        .metadata_str_any(&["clientSecret", "client_secret"])
        .is_none()
    {
        missing.push("clientSecret");
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(ApiError::new(422, format!(
        "connection '{}' uses oauth tokenAuthMethod=basic but is missing {} in oauth.providerSpecificData",
        conn.id,
        missing.join(" and ")
    )))
}

/// Error code carried by every credential/refresh failure, so routing
/// can tell "the token endpoint said no" (surface, fail over, do not
/// cool the account — fixing the refresh token must work immediately)
/// apart from an upstream auth verdict on the account itself.
pub const REFRESH_ERROR_CODE: &str = "oauth_refresh_failed";

pub fn is_subscription_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "antigravity")
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_millis() as u64
}

/// A lock belongs to an account, not a provider: Codex refresh tokens are
/// single-use. Re-read the persisted token *after* acquiring the lock.
#[derive(Default)]
pub struct OAuthClientConfig {
    pub codex_client_id: Option<String>,
    pub antigravity_client_id: Option<String>,
    pub antigravity_client_secret: Option<String>,
}

impl OAuthClientConfig {
    pub fn from_env() -> Self {
        fn value(name: &str) -> Option<String> {
            std::env::var(name).ok().filter(|s| !s.trim().is_empty())
        }
        Self {
            codex_client_id: value("CODEX_OAUTH_CLIENT_ID"),
            antigravity_client_id: value("ANTIGRAVITY_OAUTH_CLIENT_ID"),
            antigravity_client_secret: value("ANTIGRAVITY_OAUTH_CLIENT_SECRET"),
        }
    }

    pub fn validate_provider(&self, provider: &str) -> Result<(), ApiError> {
        let required = match provider {
            "codex" => vec![("CODEX_OAUTH_CLIENT_ID", &self.codex_client_id)],
            "antigravity" => vec![
                ("ANTIGRAVITY_OAUTH_CLIENT_ID", &self.antigravity_client_id),
                ("ANTIGRAVITY_OAUTH_CLIENT_SECRET", &self.antigravity_client_secret),
            ],
            _ => return Ok(()),
        };
        let missing: Vec<&str> = required.into_iter()
            .filter(|(_, value)| value.as_ref().is_none_or(|v| v.trim().is_empty()))
            .map(|(name, _)| name).collect();
        if missing.is_empty() { return Ok(()); }
        Err(ApiError::new(422, format!(
            "Missing OAuth environment variables for {provider}: {}. Register your own authorized OAuth client; see docs/subscription-providers.md#oauth-client-registration. No built-in client credentials are supplied.",
            missing.join(", ")
        )))
    }

    /// Like [`Self::validate_provider`], but per-connection metadata
    /// (`clientId`/`clientSecret`) also satisfies the requirement, field
    /// by field: a metadata client id plus an environment client secret
    /// (or the reverse) is a complete client. A connection carrying no
    /// OAuth token at all has nothing to refresh, so it needs no client
    /// yet; the requirement starts when a token is stored.
    #[allow(clippy::result_large_err)]
    pub fn validate_connection(
        &self,
        conn: &crate::server::providers_admin::ProviderConnection,
    ) -> Result<(), ApiError> {
        if !has_oauth_token(&conn.oauth) {
            return Ok(());
        }
        let has_id = conn
            .oauth
            .metadata_str_any(&["clientId", "client_id"])
            .is_some();
        let has_secret = conn
            .oauth
            .metadata_str_any(&["clientSecret", "client_secret"])
            .is_some();
        let env_id = match conn.provider.as_str() {
            "codex" => &self.codex_client_id,
            "antigravity" => &self.antigravity_client_id,
            _ => &None,
        };
        let env_secret = match conn.provider.as_str() {
            "antigravity" => &self.antigravity_client_secret,
            _ => &None,
        };
        let present = |env: &Option<String>| {
            env.as_ref().is_some_and(|v| !v.trim().is_empty())
        };
        let mut missing: Vec<&str> = Vec::new();
        match conn.provider.as_str() {
            "codex" => {
                if !has_id && !present(env_id) {
                    missing.push("CODEX_OAUTH_CLIENT_ID");
                }
            }
            "antigravity" => {
                if !has_id && !present(env_id) {
                    missing.push("ANTIGRAVITY_OAUTH_CLIENT_ID");
                }
                if !has_secret && !present(env_secret) {
                    missing.push("ANTIGRAVITY_OAUTH_CLIENT_SECRET");
                }
            }
            _ => return validate_generic_oauth_shape(conn),
        }
        if missing.is_empty() {
            return Ok(());
        }
        Err(ApiError::new(422, format!(
            "Missing OAuth environment variables for {}: {}. Register your own authorized OAuth client; see docs/subscription-providers.md#oauth-client-registration. No built-in client credentials are supplied.",
            conn.provider,
            missing.join(", ")
        )))
    }
}

#[derive(Default)]
pub struct OAuthRuntime {
    locks: dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    clients: OAuthClientConfig,
}

impl OAuthRuntime {
    /// Explicit injection keeps tests independent of process-wide environment.
    pub fn with_clients(clients: OAuthClientConfig) -> Self {
        Self { clients, ..Self::default() }
    }

    pub fn validate_provider(&self, provider: &str) -> Result<(), ApiError> {
        self.clients.validate_provider(provider)
    }

    pub async fn credentials(
        &self, state: &Arc<AppState>, id: &str, rejected_token: Option<&str>,
    ) -> Result<OAuthCredentials, ApiError> {
        self.credentials_inner(state, id, rejected_token)
            .await
            .map_err(|mut e| {
                e.code = REFRESH_ERROR_CODE.to_string();
                e
            })
    }

    #[allow(clippy::result_large_err)]
    async fn credentials_inner(
        &self, state: &Arc<AppState>, id: &str, rejected_token: Option<&str>,
    ) -> Result<OAuthCredentials, ApiError> {
        let lock = self.locks.entry(id.to_string()).or_default().clone();
        let _guard = lock.lock().await;
        let conn = state.provider_connections.get(id)
            .ok_or_else(|| ApiError::new(401, "OAuth connection no longer exists"))?;
        let mut oauth = conn.oauth.clone();
        let token = oauth.access_token.as_deref().filter(|s| !s.is_empty());
        let rejected = rejected_token.is_some() && rejected_token == token;
        // Refresh ahead of expiry by the configured skew (default
        // 60s, clamped so a stored value cannot make every request
        // refresh or none ever do).
        let skew_ms = oauth
            .provider_specific_data
            .as_ref()
            .and_then(|data| {
                data.get("refreshSkewMs")
                    .or_else(|| data.get("refresh_skew_ms"))
            })
            .and_then(Value::as_u64)
            .unwrap_or(60_000)
            .clamp(5_000, 600_000);
        let expired = oauth.expires_at.is_some_and(|expiry| expiry <= now_ms().saturating_add(skew_ms));
        if token.is_some() && !expired && !rejected { return Ok(oauth); }
        // Client configuration is only demanded when a refresh is
        // actually needed (checked after resolution below): a
        // still-valid access token must keep working on a host where
        // the client env vars are absent.
        let refresh = oauth.refresh_token.as_deref().filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::new(401, "OAuth token expired; reconnect this account"))?;
        let mut form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh.to_string()),
        ];
        // Built-in endpoints for the subscription providers; any other
        // provider refreshes against its configured `tokenUrl`. Only
        // explicitly configured account metadata can name a token URL;
        // request bodies cannot redirect refresh credentials.
        let default_endpoint = match conn.provider.as_str() {
            "codex" => Some("https://auth.openai.com/oauth/token"),
            "antigravity" => Some("https://oauth2.googleapis.com/token"),
            _ => None,
        };
        let endpoint = match oauth.token_url().or(default_endpoint) {
            Some(endpoint) => endpoint.to_string(),
            None => {
                return Err(ApiError::new(400, format!(
                    "provider '{}' does not support OAuth refresh: set oauth.providerSpecificData.tokenUrl on the connection",
                    conn.provider
                )))
            }
        };
        crate::server::providers_admin::validate_base_url(&endpoint, conn.token_ssrf_policy())
            .map_err(|e| {
                ApiError::new(
                    400,
                    format!("OAuth token endpoint refused: {e}"),
                )
            })?;
        let client_id = oauth
            .metadata_str_any(&["clientId", "client_id"])
            .map(str::to_string)
            .or_else(|| match conn.provider.as_str() {
                "codex" => self.clients.codex_client_id.clone(),
                "antigravity" => self.clients.antigravity_client_id.clone(),
                _ => None,
            })
            .filter(|v| !v.trim().is_empty());
        let client_secret = oauth
            .metadata_str_any(&["clientSecret", "client_secret"])
            .map(str::to_string)
            .or_else(|| match conn.provider.as_str() {
                "antigravity" => self.clients.antigravity_client_secret.clone(),
                _ => None,
            })
            .filter(|v| !v.trim().is_empty());
        // Subscription providers cannot refresh without a client id
        // (Antigravity also needs the secret); metadata or env both
        // count. Generic providers may legitimately have neither.
        match conn.provider.as_str() {
            "codex" if client_id.is_none() => {
                return Err(ApiError::new(422,
                    "Missing OAuth client for codex: set CODEX_OAUTH_CLIENT_ID or oauth.providerSpecificData.clientId"));
            }
            "antigravity" if client_id.is_none() || client_secret.is_none() => {
                return Err(ApiError::new(422,
                    "Missing OAuth client for antigravity: set ANTIGRAVITY_OAUTH_CLIENT_ID/ANTIGRAVITY_OAUTH_CLIENT_SECRET or oauth.providerSpecificData.clientId/clientSecret"));
            }
            _ => {}
        }
        let basic_auth = matches!(
            oauth
                .metadata_str_any(&["tokenAuthMethod", "token_auth_method"])
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Some("basic") | Some("client_secret_basic")
        );
        let mut headers = vec![
            ("accept".into(), "application/json".into()),
            ("content-type".into(), "application/x-www-form-urlencoded".into()),
        ];
        if basic_auth {
            let (Some(id), Some(secret)) = (&client_id, &client_secret) else {
                return Err(ApiError::new(422,
                    "OAuth tokenAuthMethod=basic requires clientId and clientSecret in oauth.providerSpecificData"));
            };
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{id}:{secret}"));
            headers.push(("authorization".into(), format!("Basic {encoded}")));
        } else {
            if let Some(id) = &client_id {
                form.push(("client_id", id.clone()));
            }
            if let Some(secret) = &client_secret {
                form.push(("client_secret", secret.clone()));
            }
        }
        if let Some(scope) = oauth.metadata_str("scope") {
            form.push(("scope", scope.to_string()));
        }
        if let Some(audience) = oauth.metadata_str("audience") {
            form.push(("audience", audience.to_string()));
        }
        // Operator-configured extra form fields (some providers demand
        // e.g. a resource or device id). Core grant fields win.
        if let Some(extra) = oauth
            .provider_specific_data
            .as_ref()
            .and_then(|data| data.get("refreshParams"))
            .and_then(Value::as_object)
        {
            for (key, value) in extra {
                if matches!(
                    key.as_str(),
                    "grant_type" | "refresh_token" | "client_id" | "client_secret"
                ) {
                    continue;
                }
                if let Some(value) = value.as_str() {
                    form.push((key.as_str(), value.to_string()));
                }
            }
        }
        // Refresh is subscription traffic: it leaves through the same
        // egress dispatch (pin/assignment/chain/relay, fail-closed,
        // per-egress throttle, cached clients) as the chat request it
        // unblocks, never around it.
        let response = crate::upstream::subscription::dispatch(
            state, &conn.provider, id, conn.proxy_url.as_deref(), &endpoint,
            reqwest::Method::POST,
            headers,
            Some(bytes::Bytes::from(form_body(&form))),
            state.config.request_timeout_ms,
            "OAuth token endpoint unavailable",
        ).await?;
        let status = response.status();
        if !status.is_success() {
            // Do not surface the server body: it may echo refresh credentials.
            return Err(ApiError::new(if status.as_u16() == 429 { 429 } else if status.is_server_error() { 502 } else { 401 },
                "OAuth refresh rejected; reconnect the account if the problem persists"));
        }
        let text = response
            .text_capped(crate::upstream::executor::MAX_CONTROL_BODY_BYTES)
            .await
            .map_err(|_| ApiError::new(502, "Invalid OAuth token response"))?;
        let tokens: Value = parse_token_response(&text)
            .ok_or_else(|| ApiError::new(502, "Invalid OAuth token response"))?;
        oauth.access_token = Some(tokens.get("access_token").and_then(Value::as_str)
            .filter(|s| !s.is_empty()).ok_or_else(|| ApiError::new(502, "OAuth response missing access token"))?.to_string());
        if let Some(refresh) = tokens.get("refresh_token").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            oauth.refresh_token = Some(refresh.to_string());
        }
        if let Some(id_token) = tokens.get("id_token").and_then(Value::as_str) { oauth.id_token = Some(id_token.to_string()); }
        oauth.expires_at = Some(token_expiry_ms(&tokens, now_ms()));
        match state.provider_connections.update_oauth(id, oauth.clone()) {
            Ok(true) => {}
            Ok(false) => {
                return Err(ApiError::new(500, "Cannot persist rotated OAuth credentials"))
            }
            Err(e) => {
                // Rotated tokens are live in memory; failing the request
                // would discard them. Surface loudly instead of claiming
                // they survived a restart.
                tracing::error!(connection = %id, error = %e, "rotated OAuth credentials could not be persisted");
            }
        }
        Ok(oauth)
    }
}

/// Token endpoints answer JSON, except the long tail that still
/// answers form-encoded. Accept both; anything else is invalid.
fn parse_token_response(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if value.is_object() {
            return Some(value);
        }
    }
    let mut object = serde_json::Map::new();
    for pair in text.split('&') {
        let (key, value) = pair.split_once('=')?;
        object.insert(
            crate::percent_decode(key, true),
            Value::String(crate::percent_decode(value, true)),
        );
    }
    (!object.is_empty()).then(|| Value::Object(object))
}


/// Absolute expiry from `expires_at` (epoch s or ms) when present,
/// else `now + expires_in` (number or numeric string, default 1h,
/// clamped to 30 days so a bogus value cannot pin a dead token).
fn token_expiry_ms(tokens: &Value, now: u64) -> u64 {
    if let Some(expires_at) = tokens
        .get("expires_at")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
    {
        // Seconds vs milliseconds by magnitude (year ~33658 in ms).
        let ms = if expires_at < 10_000_000_000 {
            expires_at.saturating_mul(1000)
        } else {
            expires_at
        };
        if ms > now {
            return ms;
        }
    }
    let expires_in = tokens
        .get("expires_in")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))
                .or_else(|| v.as_str()?.parse().ok())
        })
        .unwrap_or(3600)
        .min(30 * 24 * 3600);
    now.saturating_add(expires_in.saturating_mul(1000))
}

/// `application/x-www-form-urlencoded` body, as reqwest's `.form()` built
/// it before refresh moved onto the shared dispatch (which takes bytes).
fn form_body(form: &[(&str, String)]) -> String {
    fn encode(value: &str, out: &mut String) {
        for byte in value.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(byte as char)
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{byte:02X}")),
            }
        }
    }
    let mut body = String::new();
    for (index, (key, value)) in form.iter().enumerate() {
        if index > 0 {
            body.push('&');
        }
        encode(key, &mut body);
        body.push('=');
        encode(value, &mut body);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::{
        form_body, parse_token_response, token_expiry_ms, OAuthClientConfig,
        OAuthCredentials,
    };
    use crate::server::providers_admin::ProviderConnection;
    use serde_json::json;

    fn conn(provider: &str, oauth: OAuthCredentials) -> ProviderConnection {
        ProviderConnection {
            free_lane_account: false,
            id: "c1".into(),
            provider: provider.into(),
            enabled: true,
            oauth,
            ..Default::default()
        }
    }

    fn token() -> OAuthCredentials {
        OAuthCredentials {
            refresh_token: Some("refresh".into()),
            ..Default::default()
        }
    }

    #[test]
    fn oauth_client_requirement_depends_on_credential_state() {
        let no_env = OAuthClientConfig::default();
        // No token stored: nothing to refresh, no client required yet.
        assert!(no_env
            .validate_connection(&conn("antigravity", OAuthCredentials::default()))
            .is_ok());
        // Blank tokens count as absent.
        let blank = OAuthCredentials {
            access_token: Some("  ".into()),
            ..Default::default()
        };
        assert!(no_env.validate_connection(&conn("codex", blank)).is_ok());
        // Token stored, no client anywhere: both halves named.
        let err = no_env
            .validate_connection(&conn("antigravity", token()))
            .unwrap_err();
        assert!(err.message.contains("ANTIGRAVITY_OAUTH_CLIENT_ID"));
        assert!(err.message.contains("ANTIGRAVITY_OAUTH_CLIENT_SECRET"));
        // Metadata id + environment secret is a complete client, and
        // the reverse pairing works too.
        let mut oauth = token();
        oauth.provider_specific_data = Some(json!({"clientId": "meta-id"}));
        let env_secret = OAuthClientConfig {
            antigravity_client_secret: Some("env-secret".into()),
            ..Default::default()
        };
        assert!(env_secret
            .validate_connection(&conn("antigravity", oauth))
            .is_ok());
        let mut oauth = token();
        oauth.provider_specific_data = Some(json!({"clientSecret": "meta-secret"}));
        let env_id = OAuthClientConfig {
            antigravity_client_id: Some("env-id".into()),
            ..Default::default()
        };
        assert!(env_id
            .validate_connection(&conn("antigravity", oauth.clone()))
            .is_ok());
        // Only the truly missing half is named.
        let err = no_env
            .validate_connection(&conn("antigravity", oauth))
            .unwrap_err();
        assert!(err.message.contains("ANTIGRAVITY_OAUTH_CLIENT_ID"));
        assert!(!err.message.contains("ANTIGRAVITY_OAUTH_CLIENT_SECRET"));
    }

    #[test]
    fn generic_basic_oauth_requires_the_client_pair() {
        let no_env = OAuthClientConfig::default();
        let mut oauth = token();
        oauth.provider_specific_data = Some(json!({
            "tokenUrl": "https://auth.example.test/token",
            "tokenAuthMethod": "basic",
            "clientId": "only-id",
        }));
        let err = no_env
            .validate_connection(&conn("custom-provider", oauth.clone()))
            .unwrap_err();
        assert!(err.message.contains("clientSecret"), "{}", err.message);
        assert!(!err.message.contains("clientId and"), "{}", err.message);
        // Complete pair passes; body auth needs no pair.
        oauth.provider_specific_data = Some(json!({
            "tokenUrl": "https://auth.example.test/token",
            "tokenAuthMethod": "basic",
            "clientId": "id",
            "clientSecret": "secret",
        }));
        assert!(no_env
            .validate_connection(&conn("custom-provider", oauth.clone()))
            .is_ok());
        oauth.provider_specific_data = Some(json!({
            "tokenUrl": "https://auth.example.test/token",
        }));
        assert!(no_env
            .validate_connection(&conn("custom-provider", oauth))
            .is_ok());
    }

    #[test]
    fn form_body_percent_encodes_credentials() {
        let body = form_body(&[
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", "a+b/c=d e&f".to_string()),
        ]);
        assert_eq!(body, "grant_type=refresh_token&refresh_token=a%2Bb%2Fc%3Dd+e%26f");
    }

    #[test]
    fn token_response_accepts_json_and_form() {
        let json = parse_token_response(r#"{"access_token":"a","expires_in":60}"#).unwrap();
        assert_eq!(json["access_token"], "a");
        let form = parse_token_response("access_token=a%2Bb&expires_in=60").unwrap();
        assert_eq!(form["access_token"], "a+b");
        assert!(parse_token_response("not a token response").is_none());
    }

    #[test]
    fn token_expiry_prefers_absolute_and_clamps() {
        let now = 1_700_000_000_000;
        assert_eq!(
            token_expiry_ms(&json!({"expires_at": 1_700_000_600u64}), now),
            1_700_000_600_000
        );
        assert_eq!(
            token_expiry_ms(&json!({"expires_in": "120"}), now),
            now + 120_000
        );
        assert_eq!(
            token_expiry_ms(&json!({"expires_in": 999_999_999u64}), now),
            now + 30 * 24 * 3600 * 1000
        );
        assert_eq!(token_expiry_ms(&json!({}), now), now + 3_600_000);
    }
}
