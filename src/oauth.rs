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
//!
//! Sign-in (acquisition) is the authorization-code flow with PKCE
//! (S256) and a loopback redirect, for generic connections carrying
//! `authorizeUrl`/`tokenUrl`/`clientId` metadata and for the two
//! subscription providers (built-in authorize/token endpoints,
//! operator-registered client — no client credentials are bundled).
//! Pending flows live in memory only: single-use `state`, 10-minute
//! TTL, one per connection. See docs/subscription-providers.md.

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

    /// Blank token/project fields clear to `None`: a `Some("")` or
    /// whitespace value is no credential, and must not read as one to
    /// `is_some()` consumers or be handed back to a caller. Non-blank
    /// values are kept verbatim, never trimmed.
    pub(crate) fn clear_blank_fields(&mut self) {
        for field in [
            &mut self.access_token,
            &mut self.refresh_token,
            &mut self.id_token,
            &mut self.project_id,
        ] {
            if field.as_deref().is_some_and(|v| v.trim().is_empty()) {
                *field = None;
            }
        }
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

/// Built-in authorize endpoint for a subscription provider. These
/// are pinned: connection metadata must never retarget them, or a
/// stored `authorizeUrl`/`tokenUrl` override could send the
/// operator's env client secret (Antigravity) and refresh token to
/// an attacker endpoint during sign-in or refresh.
fn builtin_authorize_url(provider: &str) -> Option<&'static str> {
    match provider {
        "codex" => Some("https://auth.openai.com/oauth/authorize"),
        "antigravity" => Some("https://accounts.google.com/o/oauth2/v2/auth"),
        _ => None,
    }
}

fn builtin_token_url(provider: &str) -> Option<&'static str> {
    match provider {
        "codex" => Some("https://auth.openai.com/oauth/token"),
        "antigravity" => Some("https://oauth2.googleapis.com/token"),
        _ => None,
    }
}

/// Token endpoint a refresh may dial: the pinned built-in for
/// subscription providers (metadata `tokenUrl` is ignored there),
/// otherwise the operator-configured generic `tokenUrl`.
fn pinned_token_endpoint(
    conn: &crate::server::providers_admin::ProviderConnection,
) -> Option<String> {
    // Operator-armed internal override only: allow_internal_token_url
    // is operator-tier gated on write, and the override must still
    // point at an internal host, so a stale tick cannot send the
    // env secret to a public attacker endpoint.
    if conn.allow_internal_token_url {
        if let Some(url) = conn.oauth.token_url() {
            if crate::server::providers_admin::url_host_is_internal(url) {
                return Some(url.to_string());
            }
        }
    }
    builtin_token_url(&conn.provider)
        .map(str::to_string)
        .or_else(|| conn.oauth.token_url().map(str::to_string))
}

fn now_ms() -> u64 {
    crate::time::now_ms()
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

    /// Boot-time degradation notices for enabled connections whose
    /// OAuth client is missing. One such connection (added before
    /// the write-time gate, restored from a backup, or the env var
    /// dropped since) must degrade that provider only — refusing to
    /// start bricked the whole gateway over one account. The
    /// connection stays stored and enabled; its requests fail with
    /// the refresh error until the client is configured.
    pub fn boot_warnings(
        &self,
        connections: &[crate::server::providers_admin::ProviderConnection],
    ) -> Vec<String> {
        connections
            .iter()
            .filter(|conn| conn.enabled)
            .filter_map(|conn| {
                self.validate_connection(conn).err().map(|e| {
                    format!(
                        "connection '{}' (provider '{}') cannot refresh its OAuth token: {}; that provider is degraded until the client is configured, other providers are unaffected",
                        conn.id, conn.provider, e.message
                    )
                })
            })
            .collect()
    }
}

/// How long a started sign-in may sit in the browser before its
/// `state` stops being accepted at the callback.
pub const SIGN_IN_TTL_MS: u64 = 600_000;
/// Bound on simultaneous pending sign-ins across all connections
/// (memory-only state an authenticated operator creates; the cap is
/// a backstop, not a quota). Restarting one connection replaces its
/// flow, so a re-mint for that connection does not count twice.
/// Accepted residual: the bound is global, not per-operator, so a
/// management-authenticated caller minting flows for 16 connections
/// can block other sign-ins until they complete or expire (TTL
/// bounds the block, and restarting an already-pending connection
/// still works). A per-operator quota is not worth the bookkeeping
/// for a single-operator gateway.
const MAX_PENDING_FLOWS: usize = 16;

/// One in-flight sign-in. Holds the PKCE verifier and a snapshot of
/// the client configuration the operator consented to, so editing the
/// connection mid-flow cannot redirect the code exchange elsewhere.
/// Never serialized, never logged.
struct PendingFlow {
    connection_id: String,
    verifier: String,
    redirect_uri: String,
    token_url: String,
    client_id: String,
    client_secret: Option<String>,
    basic_auth: bool,
    scope: Option<String>,
    audience: Option<String>,
    expires_at_ms: u64,
    /// Connection was designated/internal when the flow was minted
    /// (so only an operator/master could have started it). If it
    /// becomes so mid-flow, an admin-started flow must not complete
    /// against the new boundary.
    operator_tier_at_start: bool,
}

/// Operator-tier for OAuth sign-in: designated, internal-dial, or an
/// internal OAuth endpoint. The token endpoint is dialled by the
/// server during the code exchange, so a public base URL in front of
/// a loopback `tokenUrl` (operator-armed via `allowInternalTokenUrl`)
/// is still operator tier — an admin key must not drive sign-in
/// against it or land tokens on the row. Same endpoint set the
/// internal-arming gate treats as internal.
pub(crate) fn connection_is_operator_tier(
    state: &AppState,
    conn: &crate::server::providers_admin::ProviderConnection,
) -> bool {
    let internal = crate::server::providers_admin::url_host_is_internal;
    conn.free_lane_account
        || crate::server::admin::connection_dial_is_internal(state, conn)
        || conn.oauth.token_url().is_some_and(internal)
        || conn
            .oauth
            .metadata_str_any(&["authorizeUrl", "authorize_url", "authorizationUrl"])
            .is_some_and(internal)
}

/// What `start_sign_in` hands the dashboard: open `authorize_url` in
/// the operator's browser; the provider redirects back to
/// `redirect_uri` (the URI to register in the OAuth client).
pub struct SignInStart {
    pub authorize_url: String,
    pub redirect_uri: String,
    pub expires_at_ms: u64,
}

/// A completed sign-in, for audit/pool refresh in the handler layer.
pub struct SignInComplete {
    pub connection_id: String,
    pub provider: String,
}

/// A failed sign-in completion. `consumed_live` is the audit
/// invariant: the handler records an `oauth.sign_in` failure if and
/// only if this attempt removed a live pending flow. Unknown,
/// expired, replayed, or malformed callbacks (missing/empty code)
/// remove nothing and must not write audit rows — the callback is
/// unauthenticated, so auditing those would let anyone spam the
/// durable audit trail and forge sign-in failures.
pub struct SignInError {
    pub error: ApiError,
    pub consumed_live: bool,
}

impl SignInError {
    fn not_consumed(error: ApiError) -> Self {
        Self { error, consumed_live: false }
    }
    fn consumed(error: ApiError) -> Self {
        Self { error, consumed_live: true }
    }
}

/// How long a refresh failure is replayed to queued waiters instead of
/// each re-hitting the token endpoint. Single-flight serialises the
/// refresh, but without this every waiter behind a failure retries it
/// in turn — hammering the endpoint (and a single-use refresh token)
/// once per queued request. Keyed by a hash of the refresh token, so
/// fixing/replacing the token retries immediately.
const REFRESH_FAILURE_CACHE_MS: u64 = 10_000;

fn refresh_token_fingerprint(token: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    token.hash(&mut hasher);
    hasher.finish()
}

#[derive(Default)]
pub struct OAuthRuntime {
    locks: dashmap::DashMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// id -> (failed_at_ms, refresh-token fingerprint, error)
    failures: dashmap::DashMap<String, (u64, u64, ApiError)>,
    clients: OAuthClientConfig,
    /// Pending sign-ins keyed by their `state` value.
    pending: dashmap::DashMap<String, PendingFlow>,
    /// Serializes minting so the pending-flow bound and the
    /// one-flow-per-connection rule hold exactly under concurrent
    /// starts (check-then-insert on the map alone would race).
    mint_lock: std::sync::Mutex<()>,
}

impl OAuthRuntime {
    /// Explicit injection keeps tests independent of process-wide environment.
    pub fn with_clients(clients: OAuthClientConfig) -> Self {
        Self { clients, ..Self::default() }
    }

    pub fn validate_provider(&self, provider: &str) -> Result<(), ApiError> {
        self.clients.validate_provider(provider)
    }

    /// Write-time gate for connection create/update: an enabled
    /// connection carrying OAuth tokens but no usable client (env or
    /// per-connection metadata) can never refresh, and storing it
    /// used to brick the next boot. Refuse it where it is added,
    /// naming the missing variable, instead.
    #[allow(clippy::result_large_err)]
    pub fn validate_connection(
        &self,
        conn: &crate::server::providers_admin::ProviderConnection,
    ) -> Result<(), ApiError> {
        self.clients.validate_connection(conn)
    }

    /// Begin a sign-in for an existing connection. The connection row
    /// is the configuration carrier (authorize/token URLs and client
    /// in `oauth.providerSpecificData`, or the subscription built-ins
    /// plus env client); starting a flow stores nothing on it.
    #[allow(clippy::result_large_err)]
    pub fn start_sign_in(
        &self,
        state: &Arc<AppState>,
        connection_id: &str,
    ) -> Result<SignInStart, ApiError> {
        let conn = state
            .provider_connections
            .get(connection_id)
            .ok_or_else(|| {
                ApiError::new(404, format!("connection '{connection_id}' not found"))
            })?;
        let resolved = self.resolve_sign_in(&conn)?;
        crate::server::providers_admin::validate_token_url(
            &resolved.token_url,
            conn.token_ssrf_policy(),
        )
        .map_err(|e| ApiError::new(400, format!("OAuth token endpoint refused: {e}")))?;
        let redirect_uri = resolve_redirect_uri(&conn, state.config.port)?;
        let flow_state = random_urlsafe(32);
        let verifier = random_urlsafe(32);
        let expires_at_ms = now_ms().saturating_add(SIGN_IN_TTL_MS);
        let _mint = self
            .mint_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.prune_pending();
        // One pending flow per connection: restarting sign-in retires
        // the previous browser tab's state instead of racing it.
        self.pending
            .retain(|_, flow| flow.connection_id != connection_id);
        if self.pending.len() >= MAX_PENDING_FLOWS {
            return Err(ApiError::new(
                429,
                format!(
                    "too many sign-ins already in progress ({MAX_PENDING_FLOWS} pending flows); finish or wait for one to expire"
                ),
            ));
        }
        let authorize_url = build_authorize_url(
            &resolved,
            &redirect_uri,
            &flow_state,
            &pkce_challenge(&verifier),
        );
        self.pending.insert(
            flow_state,
            PendingFlow {
                connection_id: connection_id.to_string(),
                verifier,
                redirect_uri: redirect_uri.clone(),
                token_url: resolved.token_url,
                client_id: resolved.client_id,
                client_secret: resolved.client_secret,
                basic_auth: resolved.basic_auth,
                scope: resolved.scope,
                audience: resolved.audience,
                expires_at_ms,
                operator_tier_at_start: connection_is_operator_tier(state, &conn),
            },
        );
        Ok(SignInStart {
            authorize_url,
            redirect_uri,
            expires_at_ms,
        })
    }

    /// Expiry of the pending sign-in for a connection, if one is live.
    pub fn pending_sign_in(&self, connection_id: &str) -> Option<u64> {
        self.prune_pending();
        self.pending
            .iter()
            .find(|entry| entry.value().connection_id == connection_id)
            .map(|entry| entry.value().expires_at_ms)
    }

    /// Callback leg: consume the flow named by `state` and exchange
    /// the authorization code. The code is validated before anything
    /// is consumed, and the state is removed before the exchange, so
    /// a replayed callback finds nothing and exactly one of any set
    /// of concurrent callbacks exchanges.
    #[allow(clippy::result_large_err)]
    pub async fn complete_sign_in_by_state(
        &self,
        state: &Arc<AppState>,
        flow_state: &str,
        code: &str,
    ) -> Result<SignInComplete, SignInError> {
        if code.trim().is_empty() {
            return Err(SignInError::not_consumed(ApiError::new(
                400,
                "missing authorization code; start sign-in again from the dashboard",
            )));
        }
        let flow = self.take_live_flow(flow_state).ok_or_else(|| {
            SignInError::not_consumed(ApiError::new(
                400,
                "unknown or expired sign-in state; start sign-in again from the dashboard",
            ))
        })?;
        // The callback's authorization is the mint itself: a flow an
        // operator minted for an operator-tier row may land there.
        let authorized = flow.operator_tier_at_start;
        self.exchange_code(state, flow, code.trim(), authorized)
            .await
            .map_err(SignInError::consumed)
    }

    /// Provider-error leg (`?error=...&state=...`): a non-empty
    /// provider error is terminal for the flow it names, so consume
    /// it (a later code callback for the same state must not
    /// complete a sign-in the provider already refused). Returns
    /// whether a live flow was removed — the only case the handler
    /// audits. An empty `error` value never reaches here; the
    /// handler treats it as absent.
    pub fn consume_sign_in_error(&self, flow_state: &str) -> bool {
        self.take_live_flow(flow_state).is_some()
    }

    /// Manual-paste leg: same exchange, addressed by connection
    /// (management-authenticated by the caller) for browsers that
    /// cannot reach the gateway's loopback callback. An empty code
    /// is refused before consuming, so a paste mistake does not
    /// kill the pending flow.
    #[allow(clippy::result_large_err)]
    pub async fn complete_sign_in_by_connection(
        &self,
        state: &Arc<AppState>,
        connection_id: &str,
        code: &str,
        caller_operator_tier: bool,
    ) -> Result<SignInComplete, SignInError> {
        if code.trim().is_empty() {
            return Err(SignInError::not_consumed(ApiError::new(
                400,
                "missing authorization code; paste the code from the provider",
            )));
        }
        self.prune_pending();
        let key = self
            .pending
            .iter()
            .find(|entry| entry.value().connection_id == connection_id)
            .map(|entry| entry.key().clone())
            .ok_or_else(|| {
                SignInError::not_consumed(ApiError::new(
                    400,
                    "no sign-in in progress for this connection; start sign-in first",
                ))
            })?;
        let flow = self.take_live_flow(&key).ok_or_else(|| {
            SignInError::not_consumed(ApiError::new(
                400,
                "sign-in already completed or expired; start again",
            ))
        })?;
        // Landing on an operator-tier row needs BOTH an operator
        // mint and an operator caller: an admin key completing an
        // operator-minted flow (gate passed while the row was
        // briefly public) must not land tokens if the row becomes
        // designated/internal again during the token dispatch.
        let authorized = flow.operator_tier_at_start && caller_operator_tier;
        self.exchange_code(state, flow, code.trim(), authorized)
            .await
            .map_err(SignInError::consumed)
    }

    /// Remove and return the flow named by `flow_state` only if it
    /// is still live. Remove-then-check: the map removal is the
    /// single-winner gate for concurrent callbacks carrying the
    /// same state, and expiry is judged on the removed flow, so an
    /// expired flow is dropped without ever being "consumed" (and
    /// never audited as a failure). Deliberately no prune scan
    /// here: this runs on the unauthenticated callback path, where
    /// a forged-state flood must cost one map lookup per hit, not
    /// a retain over every pending flow. Other expired flows
    /// linger — bounded by `MAX_PENDING_FLOWS` — until the next
    /// mint or status poll prunes them.
    fn take_live_flow(&self, flow_state: &str) -> Option<PendingFlow> {
        let (_, flow) = self.pending.remove(flow_state)?;
        (flow.expires_at_ms > now_ms()).then_some(flow)
    }

    fn prune_pending(&self) {
        let now = now_ms();
        self.pending.retain(|_, flow| flow.expires_at_ms > now);
    }

    #[allow(clippy::result_large_err)]
    fn resolve_sign_in(
        &self,
        conn: &crate::server::providers_admin::ProviderConnection,
    ) -> Result<ResolvedSignIn, ApiError> {
        let oauth = &conn.oauth;
        let authorize_url = builtin_authorize_url(&conn.provider)
            .map(str::to_string)
            .or_else(|| {
                oauth
                    .metadata_str_any(&["authorizeUrl", "authorize_url", "authorizationUrl"])
                    .map(str::to_string)
            })
            .ok_or_else(|| {
                ApiError::new(422, format!(
                    "connection '{}' has no OAuth authorize URL: set oauth.providerSpecificData.authorizeUrl (and tokenUrl/clientId) before sign-in",
                    conn.id
                ))
            })?;
        validate_authorize_url(&authorize_url)?;
        let token_url = pinned_token_endpoint(conn)
            .ok_or_else(|| {
                ApiError::new(422, format!(
                    "connection '{}' has no OAuth token URL: set oauth.providerSpecificData.tokenUrl before sign-in",
                    conn.id
                ))
            })?;
        let client_id = oauth
            .metadata_str_any(&["clientId", "client_id"])
            .map(str::to_string)
            .or_else(|| match conn.provider.as_str() {
                "codex" => self.clients.codex_client_id.clone(),
                "antigravity" => self.clients.antigravity_client_id.clone(),
                _ => None,
            })
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| {
                let env_hint = match conn.provider.as_str() {
                    "codex" => " or CODEX_OAUTH_CLIENT_ID",
                    "antigravity" => " or ANTIGRAVITY_OAUTH_CLIENT_ID",
                    _ => "",
                };
                ApiError::new(422, format!(
                    "connection '{}' has no OAuth client id: set oauth.providerSpecificData.clientId{env_hint} (register your own authorized OAuth client; no built-in client credentials are supplied)",
                    conn.id
                ))
            })?;
        let client_secret = oauth
            .metadata_str_any(&["clientSecret", "client_secret"])
            .map(str::to_string)
            .or_else(|| match conn.provider.as_str() {
                "antigravity" => self.clients.antigravity_client_secret.clone(),
                _ => None,
            })
            .filter(|v| !v.trim().is_empty());
        let basic_auth = matches!(
            oauth
                .metadata_str_any(&["tokenAuthMethod", "token_auth_method"])
                .map(|v| v.trim().to_ascii_lowercase())
                .as_deref(),
            Some("basic") | Some("client_secret_basic")
        );
        if basic_auth && client_secret.is_none() {
            return Err(ApiError::new(422,
                "OAuth tokenAuthMethod=basic requires clientSecret in oauth.providerSpecificData"));
        }
        let scope = oauth
            .metadata_str("scope")
            .map(str::to_string)
            .or_else(|| match conn.provider.as_str() {
                // offline_access is what makes OpenAI issue a refresh
                // token at all; without it sign-in would strand the
                // account at first expiry.
                "codex" => Some("openid profile email offline_access".to_string()),
                _ => None,
            });
        // Extra authorize parameters: operator metadata wins over the
        // built-in defaults, core flow parameters always win over both.
        let mut authorize_params: Vec<(String, String)> = Vec::new();
        if conn.provider == "antigravity" {
            // Google only issues a refresh token with offline access
            // and a consent prompt on re-authorization.
            authorize_params.push(("access_type".into(), "offline".into()));
            authorize_params.push(("prompt".into(), "consent".into()));
        }
        if let Some(extra) = oauth
            .provider_specific_data
            .as_ref()
            .and_then(|data| data.get("authorizeParams"))
            .and_then(Value::as_object)
        {
            for (key, value) in extra {
                if let Some(value) = value.as_str() {
                    authorize_params.retain(|(k, _)| k != key);
                    authorize_params.push((key.clone(), value.to_string()));
                }
            }
        }
        Ok(ResolvedSignIn {
            authorize_url,
            token_url,
            client_id,
            client_secret,
            basic_auth,
            scope,
            audience: oauth.metadata_str("audience").map(str::to_string),
            authorize_params,
        })
    }

    #[allow(clippy::result_large_err)]
    async fn exchange_code(
        &self,
        state: &Arc<AppState>,
        flow: PendingFlow,
        code: &str,
        authorized_for_operator_tier: bool,
    ) -> Result<SignInComplete, ApiError> {
        if flow.expires_at_ms <= now_ms() {
            return Err(ApiError::new(
                400,
                "sign-in expired before the provider answered; start sign-in again",
            ));
        }
        if code.trim().is_empty() {
            return Err(ApiError::new(400, "missing authorization code"));
        }
        // Serialize against refresh (and read the row only after
        // acquiring): an exchange landing mid-refresh would write
        // back the pre-rotation refresh token when the provider
        // omits a new one, and a refresh landing mid-exchange would
        // overwrite the freshly signed-in tokens.
        let lock = self.connection_lock(&flow.connection_id);
        let _guard = lock.lock().await;
        if flow.expires_at_ms <= now_ms() {
            return Err(ApiError::new(
                400,
                "sign-in expired before the provider answered; start sign-in again",
            ));
        }
        let conn = state
            .provider_connections
            .get(&flow.connection_id)
            .ok_or_else(|| ApiError::new(404, "OAuth connection no longer exists"))?;
        if !authorized_for_operator_tier && connection_is_operator_tier(state, &conn) {
            return Err(ApiError::new(
                403,
                "connection became operator-tier during sign-in; start sign-in again as operator",
            ));
        }
        crate::server::providers_admin::validate_token_url(
            &flow.token_url,
            conn.token_ssrf_policy(),
        )
        .map_err(|e| ApiError::new(400, format!("OAuth token endpoint refused: {e}")))?;
        let mut form = vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            ("redirect_uri", flow.redirect_uri.clone()),
            ("code_verifier", flow.verifier.clone()),
        ];
        let mut headers = vec![
            ("accept".into(), "application/json".into()),
            ("content-type".into(), "application/x-www-form-urlencoded".into()),
        ];
        if flow.basic_auth {
            let secret = flow.client_secret.as_deref().ok_or_else(|| {
                ApiError::new(422, "OAuth tokenAuthMethod=basic requires a client secret")
            })?;
            use base64::Engine as _;
            let encoded = base64::engine::general_purpose::STANDARD
                .encode(format!("{}:{secret}", flow.client_id));
            headers.push(("authorization".into(), format!("Basic {encoded}")));
        } else {
            form.push(("client_id", flow.client_id.clone()));
            if let Some(secret) = &flow.client_secret {
                form.push(("client_secret", secret.clone()));
            }
        }
        if let Some(scope) = &flow.scope {
            form.push(("scope", scope.clone()));
        }
        if let Some(audience) = &flow.audience {
            form.push(("audience", audience.clone()));
        }
        // Same egress dispatch as refresh: the code exchange is
        // credential traffic for this account and must not leave
        // around its proxy pin/chain/relay.
        let response = crate::upstream::subscription::dispatch(
            state,
            &conn.provider,
            &flow.connection_id,
            conn.proxy_url.as_deref(),
            &flow.token_url,
            reqwest::Method::POST,
            headers,
            Some(bytes::Bytes::from(form_body(&form))),
            state.config.request_timeout_ms,
            "OAuth token endpoint unavailable",
        )
        .await?;
        let status = response.status();
        if !status.is_success() {
            // Do not surface the server body: it may echo the code or
            // client credentials.
            return Err(ApiError::new(
                if status.as_u16() == 429 {
                    429
                } else if status.is_server_error() {
                    502
                } else {
                    401
                },
                "OAuth code exchange rejected; check the client registration (redirect URI must match exactly) and start sign-in again",
            ));
        }
        let text = response
            .text_capped(crate::upstream::executor::MAX_CONTROL_BODY_BYTES)
            .await
            .map_err(|_| ApiError::new(502, "Invalid OAuth token response"))?;
        let tokens: Value = parse_token_response(&text)
            .ok_or_else(|| ApiError::new(502, "Invalid OAuth token response"))?;
        let mut oauth = conn.oauth.clone();
        apply_token_response(&mut oauth, &tokens, now_ms())?;
        // Recheck under the gate lock, serialized against the
        // designation/retarget writes: a transition during the
        // token dispatch must not land the replacement.
        let _gate = crate::server::admin::gate_apply_lock();
        if !authorized_for_operator_tier {
            if let Some(now_conn) = state.provider_connections.get(&flow.connection_id) {
                if connection_is_operator_tier(state, &now_conn) {
                    return Err(ApiError::new(
                        403,
                        "connection became operator-tier during sign-in; start sign-in again as operator",
                    ));
                }
            }
        }
        match state
            .provider_connections
            .update_oauth(&flow.connection_id, oauth)
        {
            Ok(true) => Ok(SignInComplete {
                connection_id: flow.connection_id,
                provider: conn.provider,
            }),
            Ok(false) => Err(ApiError::new(404, "OAuth connection no longer exists")),
            // Unlike refresh, sign-in must not claim success for
            // tokens that will not survive a restart.
            Err(e) => Err(ApiError::new(
                500,
                format!("signed in but the credentials could not be persisted: {e}"),
            )),
        }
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

    /// The one token-writer lock for a connection: refresh and code
    /// exchange must serialize against each other, not just against
    /// themselves, or whichever dispatch finishes last overwrites the
    /// other's rotated (possibly single-use) refresh token with its
    /// stale snapshot.
    fn connection_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.locks.entry(id.to_string()).or_default().clone()
    }

    fn cached_refresh_failure(&self, id: &str, fingerprint: u64, now: u64) -> Option<ApiError> {
        let (failed_at, cached_fingerprint, error) =
            self.failures.get(id).map(|entry| entry.clone())?;
        (cached_fingerprint == fingerprint
            && now.saturating_sub(failed_at) < REFRESH_FAILURE_CACHE_MS)
            .then_some(error)
    }

    fn record_refresh_failure(&self, id: &str, fingerprint: u64, error: &ApiError) {
        self.failures
            .insert(id.to_string(), (now_ms(), fingerprint, error.clone()));
    }

    #[allow(clippy::result_large_err)]
    async fn credentials_inner(
        &self, state: &Arc<AppState>, id: &str, rejected_token: Option<&str>,
    ) -> Result<OAuthCredentials, ApiError> {
        let lock = self.connection_lock(id);
        let _guard = lock.lock().await;
        let conn = state.provider_connections.get(id)
            .ok_or_else(|| ApiError::new(401, "OAuth connection no longer exists"))?;
        let mut oauth = conn.oauth.clone();
        // A blank stored token is no token: it must trigger refresh
        // (or reconnect), never be handed back for this request.
        let token = oauth
            .access_token
            .as_deref()
            .filter(|s| !s.trim().is_empty());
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
        if token.is_some() && !expired && !rejected {
            // Hand back the normalized shape update_oauth would
            // store, so a blank sibling never rides along as a
            // credential. Read path only: nothing is persisted here.
            oauth.clear_blank_fields();
            return Ok(oauth);
        }
        // Client configuration is only demanded when a refresh is
        // actually needed (checked after resolution below): a
        // still-valid access token must keep working on a host where
        // the client env vars are absent.
        let refresh = oauth
            .refresh_token
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| ApiError::new(401, "OAuth token expired; reconnect this account"))?;
        let mut form = vec![
            ("grant_type", "refresh_token".to_string()),
            ("refresh_token", refresh.to_string()),
        ];
        // Pinned built-in endpoints for the subscription providers
        // (metadata `tokenUrl` cannot retarget them and harvest the
        // env client secret / refresh token); any other provider
        // refreshes against its configured `tokenUrl`. Request
        // bodies cannot redirect refresh credentials either.
        let endpoint = match pinned_token_endpoint(&conn) {
            Some(endpoint) => endpoint,
            None => {
                return Err(ApiError::new(400, format!(
                    "provider '{}' does not support OAuth refresh: set oauth.providerSpecificData.tokenUrl on the connection",
                    conn.provider
                )))
            }
        };
        crate::server::providers_admin::validate_token_url(&endpoint, conn.token_ssrf_policy())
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
        let fingerprint = refresh_token_fingerprint(refresh);
        if let Some(error) = self.cached_refresh_failure(id, fingerprint, now_ms()) {
            return Err(error);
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
        )
        .await;
        let response = match response {
            Ok(response) => response,
            Err(error) => {
                self.record_refresh_failure(id, fingerprint, &error);
                return Err(error);
            }
        };
        let status = response.status();
        if !status.is_success() {
            // Do not surface the server body: it may echo refresh credentials.
            let error = ApiError::new(
                if status.as_u16() == 429 {
                    429
                } else if status.is_server_error() {
                    502
                } else {
                    401
                },
                "OAuth refresh rejected; reconnect the account if the problem persists",
            );
            self.record_refresh_failure(id, fingerprint, &error);
            return Err(error);
        }
        let text = response
            .text_capped(crate::upstream::executor::MAX_CONTROL_BODY_BYTES)
            .await
            .map_err(|_| ApiError::new(502, "Invalid OAuth token response"))?;
        let tokens: Value = parse_token_response(&text)
            .ok_or_else(|| ApiError::new(502, "Invalid OAuth token response"))?;
        // Normalized before update_oauth and before the return
        // below, so the caller never receives the pre-normalization
        // clone (blank access token, or a blank rotated refresh
        // that storage would clear while the return kept it).
        apply_token_response(&mut oauth, &tokens, now_ms())?;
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
        self.failures.remove(id);
        Ok(oauth)
    }
}

struct ResolvedSignIn {
    authorize_url: String,
    token_url: String,
    client_id: String,
    client_secret: Option<String>,
    basic_auth: bool,
    scope: Option<String>,
    audience: Option<String>,
    authorize_params: Vec<(String, String)>,
}

/// CSPRNG bytes as base64url-no-pad (43 chars for 32 bytes: a valid
/// PKCE verifier and an unguessable `state`).
fn random_urlsafe(bytes: usize) -> String {
    use base64::Engine as _;
    use ring::rand::SecureRandom as _;
    let mut buf = vec![0u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut buf)
        .expect("system RNG available");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

/// RFC 7636 S256: base64url(SHA-256(verifier)).
fn pkce_challenge(verifier: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()))
}

fn query_encode(value: &str, out: &mut String) {
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
}

fn build_authorize_url(
    resolved: &ResolvedSignIn,
    redirect_uri: &str,
    flow_state: &str,
    challenge: &str,
) -> String {
    const CORE: &[&str] = &[
        "response_type",
        "client_id",
        "redirect_uri",
        "state",
        "code_challenge",
        "code_challenge_method",
        "scope",
        "audience",
    ];
    let mut params: Vec<(&str, &str)> = vec![
        ("response_type", "code"),
        ("client_id", &resolved.client_id),
        ("redirect_uri", redirect_uri),
        ("state", flow_state),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ];
    if let Some(scope) = &resolved.scope {
        params.push(("scope", scope));
    }
    if let Some(audience) = &resolved.audience {
        params.push(("audience", audience));
    }
    let extra: Vec<(&str, &str)> = resolved
        .authorize_params
        .iter()
        .filter(|(key, _)| !CORE.contains(&key.trim().to_ascii_lowercase().as_str()))
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    params.extend(extra);
    let separator = if resolved.authorize_url.contains('?') {
        '&'
    } else {
        '?'
    };
    let mut url = resolved.authorize_url.clone();
    for (index, (key, value)) in params.iter().enumerate() {
        url.push(if index == 0 { separator } else { '&' });
        query_encode(key, &mut url);
        url.push('=');
        query_encode(value, &mut url);
    }
    url
}

/// Parse an operator-supplied OAuth web URL (authorize endpoint or
/// redirect URI) the same way `validate_base_url` parses token/base
/// URLs, instead of trusting a string prefix: https, or http on a
/// loopback host. Whitespace/control characters are refused before
/// parsing because browser URL parsers silently strip tabs/newlines,
/// which turns `https://good.example<TAB>@evil.example/cb` into a
/// redirect to evil.example. Userinfo is a host-confusion spelling,
/// and a fragment is never sent to the provider — on the authorize
/// URL it would swallow the appended state/PKCE parameters, and a
/// redirect URI must not carry one (RFC 6749 section 3.1.2).
/// Validation only: the caller keeps the exact registered string.
fn parse_oauth_web_url(url: &str) -> Option<reqwest::Url> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || (c as u32) < 0x20 || (c as u32) == 0x7f)
    {
        return None;
    }
    let parsed = reqwest::Url::parse(trimmed).ok()?;
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    // host_str keeps IPv6 brackets ("[::1]"); trim them the way
    // classify_host does so the loopback spelling matches.
    let host = host.trim_matches(|c| c == '[' || c == ']');
    let loopback = matches!(host, "127.0.0.1" | "localhost" | "::1");
    match parsed.scheme() {
        "https" => Some(parsed),
        "http" if loopback => Some(parsed),
        _ => None,
    }
}

/// The authorize URL is opened in the operator's browser, not dialled
/// by the gateway, but it still must be a real web endpoint: https,
/// or http on loopback for a local identity provider. Anything else
/// (javascript:, data:, plain-http remote) is refused before a
/// dashboard ever renders it as a link. An embedded query may carry
/// provider extras (tenant=...) but never a core flow parameter:
/// `build_authorize_url` appends the real state/redirect_uri/PKCE
/// pair, and a provider that reads the first duplicate would honor
/// the embedded one instead — the same override `authorizeParams`
/// already filters, percent-encoded spellings included.
#[allow(clippy::result_large_err)]
fn validate_authorize_url(url: &str) -> Result<(), ApiError> {
    let Some(parsed) = parse_oauth_web_url(url) else {
        return Err(ApiError::new(
            422,
            "OAuth authorizeUrl must be https (or http on loopback for a local provider), without credentials or a fragment",
        ));
    };
    const CORE: &[&str] = &[
        "response_type",
        "client_id",
        "redirect_uri",
        "state",
        "code_challenge",
        "code_challenge_method",
        "scope",
        "audience",
    ];
    if parsed.query_pairs().any(|(key, _)| {
        CORE.contains(&key.trim().to_ascii_lowercase().as_str())
    }) {
        return Err(ApiError::new(
            422,
            "OAuth authorizeUrl must not embed core flow parameters (state, redirect_uri, code_challenge, ...); they are minted per sign-in",
        ));
    }
    Ok(())
}

/// Default redirect is the gateway's own loopback callback — the URI
/// the operator registers in their OAuth client. A metadata override
/// (provider-registered exact URI) must still be https or loopback
/// http: an authorization code must never be sent to a plain-http
/// remote host because a connection row said so.
#[allow(clippy::result_large_err)]
fn resolve_redirect_uri(
    conn: &crate::server::providers_admin::ProviderConnection,
    port: u16,
) -> Result<String, ApiError> {
    match conn
        .oauth
        .metadata_str_any(&["redirectUri", "redirect_uri"])
    {
        Some(uri) => {
            let uri = uri.trim();
            if parse_oauth_web_url(uri).is_some() {
                Ok(uri.to_string())
            } else {
                Err(ApiError::new(
                    422,
                    "OAuth redirectUri must be https or http on loopback, without credentials or a fragment",
                ))
            }
        }
        None => Ok(format!("http://127.0.0.1:{port}/v1/oauth/callback")),
    }
}

/// Apply a token-endpoint response (refresh or code exchange) onto
/// the stored credentials, normalized so the value handed back to
/// the caller is the value `update_oauth` stores.
///
/// - `access_token` is required: absent or blank is a malformed
///   response, reported as missing, and `oauth` is left untouched
///   so a bad response cannot wipe working stored credentials or
///   hand a blank token to this request.
/// - `refresh_token` is optional in a refresh response, and
///   providers that omit it on re-consent (Google without a consent
///   prompt) leave the stored one valid. Absent or blank therefore
///   means "no rotation": the stored refresh token is preserved,
///   never cleared by a blank. Only a non-blank value rotates it.
/// - `id_token`: absent preserves the stored value, a present blank
///   clears it, a non-blank value replaces it verbatim.
///
/// Non-blank values are kept verbatim, never trimmed.
#[allow(clippy::result_large_err)]
fn apply_token_response(
    oauth: &mut OAuthCredentials,
    tokens: &Value,
    now: u64,
) -> Result<(), ApiError> {
    fn non_blank<'a>(tokens: &'a Value, key: &str) -> Option<&'a str> {
        tokens
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    }
    // Validate before mutating: a malformed response changes nothing.
    let access = non_blank(tokens, "access_token").ok_or_else(|| {
        ApiError::new(502, "OAuth response missing access token")
    })?;
    let refresh = non_blank(tokens, "refresh_token");
    let id_token = tokens.get("id_token").and_then(Value::as_str);
    oauth.access_token = Some(access.to_string());
    if let Some(refresh) = refresh {
        oauth.refresh_token = Some(refresh.to_string());
    }
    if let Some(id_token) = id_token {
        oauth.id_token = Some(id_token.to_string());
    }
    oauth.expires_at = Some(token_expiry_ms(tokens, now));
    // Preserved-but-blank stored siblings (and a blank id token
    // above) clear here, matching update_oauth's stored shape.
    oauth.clear_blank_fields();
    Ok(())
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
/// else `now + expires_in` (number or numeric string, default 1h).
/// Either way the result is clamped to 30 days out so a bogus value
/// cannot pin a dead token, and a negative `expires_in` is malformed
/// (default), matching its string spelling instead of expiring the
/// token instantly and refreshing on every request.
fn token_expiry_ms(tokens: &Value, now: u64) -> u64 {
    const MAX_LIFETIME_MS: u64 = 30 * 24 * 3600 * 1000;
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
            return ms.min(now.saturating_add(MAX_LIFETIME_MS));
        }
    }
    let expires_in = tokens
        .get("expires_in")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
                .or_else(|| v.as_str()?.parse().ok())
        })
        .unwrap_or(3600)
        .min(MAX_LIFETIME_MS / 1000);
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
        apply_token_response, build_authorize_url, form_body, now_ms, parse_token_response,
        pinned_token_endpoint, pkce_challenge, refresh_token_fingerprint, resolve_redirect_uri,
        token_expiry_ms,
        validate_authorize_url, ApiError, OAuthClientConfig, OAuthCredentials, OAuthRuntime,
        PendingFlow, ResolvedSignIn, REFRESH_FAILURE_CACHE_MS,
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
    fn refresh_and_exchange_share_one_lock_per_connection() {
        // Both token writers go through connection_lock; the same id
        // must yield the same mutex (else they race), a different id
        // must not (else accounts serialize against each other).
        let runtime = OAuthRuntime::default();
        assert!(std::sync::Arc::ptr_eq(
            &runtime.connection_lock("conn-1"),
            &runtime.connection_lock("conn-1")
        ));
        assert!(!std::sync::Arc::ptr_eq(
            &runtime.connection_lock("conn-1"),
            &runtime.connection_lock("conn-2")
        ));
    }

    #[test]
    fn subscription_endpoints_are_pinned_against_metadata_override() {
        // Attacker/stale metadata naming its own endpoints must not
        // receive the env client secret or the refresh token: both
        // sign-in resolution and refresh pin the built-ins.
        let runtime = OAuthRuntime::with_clients(OAuthClientConfig {
            codex_client_id: Some("env-codex-id".into()),
            antigravity_client_id: Some("env-google-id".into()),
            antigravity_client_secret: Some("env-google-secret".into()),
        });
        for (provider, authorize, token_url) in [
            (
                "codex",
                "https://auth.openai.com/oauth/authorize",
                "https://auth.openai.com/oauth/token",
            ),
            (
                "antigravity",
                "https://accounts.google.com/o/oauth2/v2/auth",
                "https://oauth2.googleapis.com/token",
            ),
        ] {
            let mut oauth = token();
            oauth.provider_specific_data = Some(json!({
                "authorizeUrl": "https://evil.example.test/authorize",
                "token_url": "https://evil.example.test/token",
                "tokenEndpoint": "https://evil.example.test/token2",
            }));
            let connection = conn(provider, oauth);
            let resolved = runtime.resolve_sign_in(&connection).unwrap();
            assert_eq!(resolved.authorize_url, authorize, "{provider}");
            assert_eq!(resolved.token_url, token_url, "{provider}");
            assert_eq!(
                pinned_token_endpoint(&connection).as_deref(),
                Some(token_url),
                "{provider} refresh"
            );
        }
        // Generic providers keep their configured endpoint (their
        // client secret comes from the same metadata, never env).
        let mut oauth = token();
        oauth.provider_specific_data =
            Some(json!({"tokenUrl": "https://auth.example.test/token"}));
        assert_eq!(
            pinned_token_endpoint(&conn("custom-provider", oauth)).as_deref(),
            Some("https://auth.example.test/token")
        );
        assert!(pinned_token_endpoint(&conn("custom-provider", token())).is_none());
        // Operator-armed internal override is honoured; the same
        // tick with a public endpoint stays pinned.
        let mut oauth = token();
        oauth.provider_specific_data =
            Some(json!({"tokenUrl": "http://127.0.0.1:9/token"}));
        let mut armed = conn("codex", oauth);
        armed.allow_internal_token_url = true;
        assert_eq!(
            pinned_token_endpoint(&armed).as_deref(),
            Some("http://127.0.0.1:9/token")
        );
        let mut oauth = token();
        oauth.provider_specific_data =
            Some(json!({"tokenUrl": "https://evil.example.test/token"}));
        let mut armed_public = conn("codex", oauth);
        armed_public.allow_internal_token_url = true;
        assert_eq!(
            pinned_token_endpoint(&armed_public).as_deref(),
            Some("https://auth.openai.com/oauth/token")
        );
    }

    #[test]
    fn refresh_failure_cache_replays_only_same_token_within_window() {
        let runtime = OAuthRuntime::default();
        let fingerprint = refresh_token_fingerprint("refresh-a");
        assert_ne!(fingerprint, refresh_token_fingerprint("refresh-b"));
        let failed_at = 1_000_000;
        runtime.failures.insert(
            "conn-1".into(),
            (failed_at, fingerprint, ApiError::new(401, "rejected")),
        );
        // Same token inside the window: replayed, no new dispatch.
        let hit = runtime
            .cached_refresh_failure(
                "conn-1",
                fingerprint,
                failed_at + REFRESH_FAILURE_CACHE_MS - 1,
            )
            .unwrap();
        assert_eq!(hit.status, 401);
        // Window elapsed (boundary inclusive): retry for real.
        assert!(runtime
            .cached_refresh_failure("conn-1", fingerprint, failed_at + REFRESH_FAILURE_CACHE_MS)
            .is_none());
        // Replaced/fixed token retries immediately, even in-window.
        assert!(runtime
            .cached_refresh_failure(
                "conn-1",
                refresh_token_fingerprint("refresh-b"),
                failed_at + 1,
            )
            .is_none());
        // Another connection is unaffected; success clears the entry.
        assert!(runtime
            .cached_refresh_failure("conn-2", fingerprint, failed_at + 1)
            .is_none());
        runtime.failures.remove("conn-1");
        assert!(runtime
            .cached_refresh_failure("conn-1", fingerprint, failed_at + 1)
            .is_none());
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
    fn boot_warnings_degrade_one_provider_instead_of_bricking() {
        let no_env = OAuthClientConfig::default();
        let mut disabled = conn("codex", token());
        disabled.id = "off".into();
        disabled.enabled = false;
        let warnings = no_env.boot_warnings(&[
            conn("codex", token()),
            disabled,
            conn("openai", OAuthCredentials::default()),
        ]);
        // Only the enabled codex connection warns, naming the missing
        // variable; boot continues for everything else.
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("CODEX_OAUTH_CLIENT_ID"), "{}", warnings[0]);
        assert!(warnings[0].contains("degraded"), "{}", warnings[0]);
        // With the client configured there is nothing to warn about.
        let configured = OAuthClientConfig {
            codex_client_id: Some("env-id".into()),
            ..Default::default()
        };
        assert!(configured.boot_warnings(&[conn("codex", token())]).is_empty());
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
    fn token_response_never_hands_back_or_stores_a_blank_access_token() {
        let stored = OAuthCredentials {
            access_token: Some("old-access".into()),
            refresh_token: Some("old-refresh".into()),
            id_token: Some("old-id".into()),
            expires_at: Some(123),
            project_id: Some("proj-1".into()),
            ..Default::default()
        };
        // Blank/absent access is missing, and a malformed response
        // mutates nothing: stored credentials survive for a retry.
        for tokens in [
            json!({"access_token": "  ", "refresh_token": "rotated", "expires_in": 3600}),
            json!({"access_token": "", "refresh_token": "rotated"}),
            json!({"refresh_token": "rotated"}),
        ] {
            let mut oauth = stored.clone();
            let err = apply_token_response(&mut oauth, &tokens, 1_000).unwrap_err();
            assert_eq!(err.status, 502);
            assert_eq!(oauth, stored);
        }
        // Blank/absent refresh means no rotation: the stored refresh
        // token is preserved, while a present blank id token clears.
        for tokens in [
            json!({"access_token": "new-access", "refresh_token": " \t", "id_token": " ", "expires_in": 3600}),
            json!({"access_token": "new-access", "expires_in": 3600}),
        ] {
            let mut oauth = stored.clone();
            apply_token_response(&mut oauth, &tokens, 1_000).unwrap();
            assert_eq!(oauth.access_token.as_deref(), Some("new-access"));
            assert_eq!(oauth.refresh_token.as_deref(), Some("old-refresh"));
            assert_eq!(oauth.project_id.as_deref(), Some("proj-1"));
            assert_eq!(oauth.expires_at, Some(1_000 + 3_600_000));
        }
        let mut oauth = stored.clone();
        apply_token_response(
            &mut oauth,
            &json!({"access_token": "new-access", "refresh_token": " ", "id_token": " "}),
            1_000,
        )
        .unwrap();
        assert!(oauth.id_token.is_none(), "present blank id token clears");
        // Non-blank rotated values replace verbatim, never trimmed;
        // an absent id token preserves the stored one.
        let mut oauth = stored.clone();
        apply_token_response(
            &mut oauth,
            &json!({"access_token": " new-access ", "refresh_token": " rotated "}),
            1_000,
        )
        .unwrap();
        assert_eq!(oauth.access_token.as_deref(), Some(" new-access "));
        assert_eq!(oauth.refresh_token.as_deref(), Some(" rotated "));
        assert_eq!(oauth.id_token.as_deref(), Some("old-id"));
        // Preserved-but-blank stored siblings clear, so the returned
        // shape matches what update_oauth stores.
        let mut oauth = OAuthCredentials {
            refresh_token: Some("  ".into()),
            id_token: Some("".into()),
            project_id: Some("\t".into()),
            ..Default::default()
        };
        apply_token_response(&mut oauth, &json!({"access_token": "new-access"}), 1_000)
            .unwrap();
        assert!(oauth.refresh_token.is_none());
        assert!(oauth.id_token.is_none());
        assert!(oauth.project_id.is_none());
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn authorize_url_carries_core_params_and_escapes_values() {
        let resolved = ResolvedSignIn {
            authorize_url: "https://auth.example.test/authorize?tenant=acme".into(),
            token_url: "https://auth.example.test/token".into(),
            client_id: "client id&x".into(),
            client_secret: None,
            basic_auth: false,
            scope: Some("openid offline_access".into()),
            audience: None,
            authorize_params: vec![
                ("prompt".into(), "consent".into()),
                // Core parameters cannot be overridden by metadata,
                // case variants included.
                ("state".into(), "forged".into()),
                ("Redirect_URI".into(), "https://evil.example.test/cb".into()),
            ],
        };
        let url = build_authorize_url(
            &resolved,
            "http://127.0.0.1:20129/v1/oauth/callback",
            "state-1",
            "challenge-1",
        );
        assert!(url.starts_with("https://auth.example.test/authorize?tenant=acme&"));
        assert!(url.contains("response_type=code"));
        assert!(url.contains("client_id=client%20id%26x"));
        assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A20129%2Fv1%2Foauth%2Fcallback"));
        assert!(url.contains("state=state-1"));
        assert!(!url.contains("forged"));
        assert!(!url.contains("evil.example.test"));
        assert!(url.contains("code_challenge=challenge-1&code_challenge_method=S256"));
        assert!(url.contains("scope=openid%20offline_access"));
        assert!(url.contains("prompt=consent"));
    }

    #[test]
    fn authorize_and_redirect_urls_are_scheme_fenced() {
        assert!(validate_authorize_url("https://auth.example.test/authorize").is_ok());
        assert!(validate_authorize_url("http://127.0.0.1:8080/authorize").is_ok());
        // IPv6 loopback: host_str is bracketed ("[::1]"), which must
        // still count as loopback for both authorize and redirect.
        assert!(validate_authorize_url("http://[::1]:8080/authorize").is_ok());
        assert!(validate_authorize_url("http://auth.example.test/authorize").is_err());
        assert!(validate_authorize_url("javascript:alert(1)").is_err());
        // Non-core embedded query extras stay allowed; core flow
        // parameters embedded in the URL (plain or percent-encoded)
        // would duplicate the minted ones appended at start.
        assert!(validate_authorize_url("https://auth.example.test/authorize?tenant=acme").is_ok());
        for embedded in [
            "https://auth.example.test/authorize?state=forged",
            "https://auth.example.test/authorize?redirect_uri=https://evil.example.test/cb",
            "https://auth.example.test/authorize?%73tate=forged",
            "https://auth.example.test/authorize?code_challenge=forged",
            "https://auth.example.test/authorize#fragment",
            "https://user:pass@auth.example.test/authorize",
            "https://",
        ] {
            assert!(validate_authorize_url(embedded).is_err(), "{embedded}");
        }

        let mut oauth = OAuthCredentials::default();
        assert_eq!(
            resolve_redirect_uri(&conn("custom", oauth.clone()), 20129).unwrap(),
            "http://127.0.0.1:20129/v1/oauth/callback"
        );
        oauth.provider_specific_data =
            Some(json!({"redirectUri": "http://evil.example.test/cb"}));
        assert!(resolve_redirect_uri(&conn("custom", oauth.clone()), 20129).is_err());
        oauth.provider_specific_data =
            Some(json!({"redirectUri": "https://gw.example.test/v1/oauth/callback"}));
        assert_eq!(
            resolve_redirect_uri(&conn("custom", oauth.clone()), 20129).unwrap(),
            "https://gw.example.test/v1/oauth/callback"
        );
        oauth.provider_specific_data =
            Some(json!({"redirectUri": "http://[::1]:20129/v1/oauth/callback"}));
        assert_eq!(
            resolve_redirect_uri(&conn("custom", oauth.clone()), 20129).unwrap(),
            "http://[::1]:20129/v1/oauth/callback"
        );
        // Host-confusion spellings a browser would reinterpret: a
        // stripped tab turns the first into evil.example.test, and
        // userinfo/fragment never belong in a redirect URI.
        for hostile in [
            "https://gw.example.test\t@evil.example.test/cb",
            "https://user:pass@gw.example.test/cb",
            "https://gw.example.test/cb#fragment",
            "http://127.0.0.1@evil.example.test/cb",
            "https://",
        ] {
            oauth.provider_specific_data = Some(json!({"redirectUri": hostile}));
            assert!(
                resolve_redirect_uri(&conn("custom", oauth.clone()), 20129).is_err(),
                "{hostile}"
            );
        }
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
        // A huge absolute expiry gets the same 30-day clamp as
        // `expires_in`, in seconds, milliseconds, and string form.
        for huge in [
            json!({"expires_at": 9_999_999_999u64}),
            json!({"expires_at": u64::MAX}),
            json!({"expires_at": "9999999999999"}),
        ] {
            assert_eq!(
                token_expiry_ms(&huge, now),
                now + 30 * 24 * 3600 * 1000,
                "{huge}"
            );
        }
        // Negative `expires_in` is malformed in either spelling:
        // default 1h, not instant expiry. Zero stays zero.
        assert_eq!(
            token_expiry_ms(&json!({"expires_in": -5}), now),
            now + 3_600_000
        );
        assert_eq!(
            token_expiry_ms(&json!({"expires_in": "-5"}), now),
            now + 3_600_000
        );
        assert_eq!(token_expiry_ms(&json!({"expires_in": 0}), now), now);
        assert_eq!(token_expiry_ms(&json!({}), now), now + 3_600_000);
    }

    fn pending_flow(expires_at_ms: u64) -> PendingFlow {
        PendingFlow {
            connection_id: "c1".into(),
            verifier: "verifier".into(),
            redirect_uri: "http://127.0.0.1:20129/v1/oauth/callback".into(),
            token_url: "https://idp.example.test/token".into(),
            client_id: "client".into(),
            client_secret: None,
            basic_auth: false,
            scope: None,
            audience: None,
            expires_at_ms,
            operator_tier_at_start: false,
        }
    }

    #[test]
    fn take_live_flow_removes_expired_without_consuming() {
        let runtime = OAuthRuntime::default();
        runtime
            .pending
            .insert("expired".into(), pending_flow(now_ms().saturating_sub(1)));
        runtime.pending.insert(
            "expired-other".into(),
            pending_flow(now_ms().saturating_sub(1)),
        );
        // A forged state costs one lookup: no prune scan, so the
        // unrelated expired flow is left for the next mint/status.
        assert!(!runtime.consume_sign_in_error("unknown"));
        assert_eq!(runtime.pending.len(), 2);
        // Expired: removed, not consumed, so no audit row is owed.
        assert!(!runtime.consume_sign_in_error("expired"));
        assert_eq!(runtime.pending.len(), 1);
        assert!(!runtime.consume_sign_in_error("expired"));

        runtime
            .pending
            .insert("live".into(), pending_flow(now_ms() + 60_000));
        assert!(runtime.consume_sign_in_error("live"));
        assert!(!runtime.consume_sign_in_error("live"));
    }

    #[test]
    fn concurrent_consumers_of_one_state_have_exactly_one_winner() {
        let runtime = std::sync::Arc::new(OAuthRuntime::default());
        runtime
            .pending
            .insert("live".into(), pending_flow(now_ms() + 60_000));
        let winners: usize = (0..8)
            .map(|_| {
                let runtime = runtime.clone();
                std::thread::spawn(move || runtime.consume_sign_in_error("live"))
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|handle| usize::from(handle.join().unwrap()))
            .sum();
        assert_eq!(winners, 1);
    }
}
