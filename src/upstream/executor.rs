//! Upstream HTTP execution (parity: `open-sse/executors/base.ts` +
//! provider-specific URL/header builders in `open-sse/config/providers/shared.ts`).

use crate::config::Config;
use crate::errors::ApiError;
use crate::registry::{sanitize_path, AuthHeader, Format, Registry, RegistryEntry, StoredCompatApiType};
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::{Client, Method};
use serde_json::Value;
use std::time::Duration;

/// Failed upstream dispatch. One error type covers both the regular reqwest
/// path and the Bun-shaped free-lane transport, so call sites keep formatting
/// `network error: {e}` (and their diagnostics keep including the transport's
/// own message, such as a TLS verification failure).
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Transport(String),
    /// The free-lane request never reached the upstream because its egress
    /// (proxy tunnel) failed. Retryable through another exit; it says nothing
    /// about the credential or the model.
    #[error("egress error: {0}")]
    Egress(String),
}

/// One upstream response, whichever transport produced it.
///
/// Almost every provider goes through reqwest. The OpenCode free lane cannot:
/// its fingerprint gate requires Bun's ClientHello and Bun's HTTP/1.1 header
/// layout, so its response is a stream of chunks off a raw socket. The call
/// sites only need the status, the headers, the body as text/bytes, or the
/// body as a byte stream, so both variants are exposed through one type.
pub struct UpstreamResponse {
    status: reqwest::StatusCode,
    headers: reqwest::header::HeaderMap,
    body: UpstreamBody,
}

enum UpstreamBody {
    Reqwest(Box<reqwest::Response>),
    Stream(BoxStream<'static, std::io::Result<Bytes>>),
}

impl UpstreamResponse {
    fn from_reqwest(response: reqwest::Response) -> Self {
        Self {
            status: response.status(),
            headers: response.headers().clone(),
            body: UpstreamBody::Reqwest(Box::new(response)),
        }
    }

    /// Status of the response, as the HTTP client reports it.
    pub fn status(&self) -> reqwest::StatusCode {
        self.status
    }

    /// Response headers.
    pub fn headers(&self) -> &reqwest::header::HeaderMap {
        &self.headers
    }

    /// Read the whole body as text (lossy on invalid UTF-8, like reqwest's
    /// `text` for the JSON/SSE payloads this gateway consumes).
    pub async fn text(self) -> Result<String, UpstreamError> {
        match self.body {
            UpstreamBody::Reqwest(response) => Ok(response.text().await?),
            UpstreamBody::Stream(mut stream) => {
                let mut raw = Vec::new();
                while let Some(chunk) = stream.next().await {
                    raw.extend_from_slice(&chunk?);
                }
                Ok(String::from_utf8_lossy(&raw).into_owned())
            }
        }
    }

    /// Read the whole body as bytes.
    pub async fn bytes(self) -> Result<Bytes, UpstreamError> {
        match self.body {
            UpstreamBody::Reqwest(response) => Ok(response.bytes().await?),
            UpstreamBody::Stream(mut stream) => {
                let mut raw = Vec::new();
                while let Some(chunk) = stream.next().await {
                    raw.extend_from_slice(&chunk?);
                }
                Ok(Bytes::from(raw))
            }
        }
    }

    /// Stream the body as byte chunks. Transport errors surface as
    /// `std::io::Error` on both paths so the SSE pumps handle them alike.
    pub fn bytes_stream(self) -> BoxStream<'static, std::io::Result<Bytes>> {
        match self.body {
            UpstreamBody::Reqwest(response) => {
                Box::pin(response.bytes_stream().map(|chunk| {
                    chunk.map_err(|error| std::io::Error::other(error.to_string()))
                }))
            }
            UpstreamBody::Stream(stream) => stream,
        }
    }
}

pub struct UpstreamClient {
    http: Client,
}

/// The User-Agent the OpenCode CLI sends.
pub const OFFICIAL_USER_AGENT: &str = "opencode/latest/2.1.4/cli";

/// The four header names the official client uses for one session value.
pub const SESSION_HEADER_NAMES: [&str; 4] = [
    "x-opencode-session",
    "x-opencode-session-id",
    "x-session-id",
    "x-session-affinity",
];

const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn oc_id_clock() -> &'static std::sync::Mutex<(u64, u64)> {
    static CLOCK: std::sync::OnceLock<std::sync::Mutex<(u64, u64)>> = std::sync::OnceLock::new();
    CLOCK.get_or_init(|| std::sync::Mutex::new((0, 0)))
}

fn next_oc_counter(now_ms: u128) -> u64 {
    let now = now_ms.min(u128::from(u64::MAX)) as u64;
    let mut clock = oc_id_clock().lock().unwrap_or_else(|e| e.into_inner());
    if clock.0 != now {
        clock.0 = now;
        clock.1 = 0;
    }
    clock.1 = clock.1.wrapping_add(1);
    clock.1
}

fn random_base62_tail() -> String {
    use rand::Rng as _;
    let mut rng = rand::rng();
    (0..14)
        .map(|_| BASE62[rng.random_range(0..BASE62.len())] as char)
        .collect()
}

/// One 26-character OpenCode id body: a 12-hex timestamp prefix plus 14 random
/// base62 characters. `descending` is true for `ses_`, false for `msg_`.
///
/// The free tier decodes the 12-hex prefix as a timestamp+counter (inverted for
/// `ses_` so ids sort newest-first) and refuses arbitrary shapes with
/// `403 FreeTierError`, so the prefix is not cosmetic.
fn new_oc_shape_id(descending: bool) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let counter = u128::from(next_oc_counter(now) % 64);
    let raw = ((now << 12) + counter) & 0xffff_ffff_ffff;
    let value = if descending { (!raw) & 0xffff_ffff_ffff } else { raw };
    format!("{value:012x}{}", random_base62_tail())
}

/// A fresh `ses_` session id.
pub fn new_session_id() -> String {
    format!("ses_{}", new_oc_shape_id(true))
}

/// A fresh `msg_` request id.
pub fn new_request_id() -> String {
    format!("msg_{}", new_oc_shape_id(false))
}

/// Point every session header at `session`, adding any the caller did not set.
pub fn set_session_headers(headers: &mut Vec<(String, String)>, session: &str) {
    for name in SESSION_HEADER_NAMES {
        match headers
            .iter_mut()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
        {
            Some(slot) => slot.1 = session.to_string(),
            None => headers.push((name.to_string(), session.to_string())),
        }
    }
}

fn add_opencode_headers(provider: &str, headers: &mut Vec<(String, String)>) {
    if !matches!(provider, "opencode" | "opencode-zen" | "opencode-go") {
        return;
    }
    // The official client sends one session id under four names. The free
    // tier decodes the first 12 hex characters as an inverted timestamp
    // (`ses_` descending, `msg_` ascending); a random UUID is refused with
    // 403 FreeTierError even when every header is present.
    let session = new_session_id();
    set_session_headers(headers, &session);
    headers.push(("x-opencode-client".into(), "cli".into()));
    headers.push(("x-opencode-project".into(), "global".into()));
    headers.push((
        "user-agent".into(),
        OFFICIAL_USER_AGENT.into(),
    ));
    if provider == "opencode-go" {
        // The Go surface expects the ascending message id; the inference
        // surface rejects the header's mere presence.
        headers.push((
            "x-opencode-request".into(),
            new_request_id(),
        ));
    }
}

impl UpstreamClient {
    pub fn new(config: &Config) -> Self {
        let http = Client::builder()
            .connect_timeout(Duration::from_millis(config.connect_timeout_ms))
            .timeout(Duration::from_millis(config.request_timeout_ms))
            .build()
            .expect("reqwest client");
        Self { http }
    }

    /// Dispatch through reqwest (every provider except the free lane).
    pub async fn execute(
        &self,
        url: &str,
        method: Method,
        headers: Vec<(String, String)>,
        body: Option<Bytes>,
        timeout_ms: u64,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let mut req = self.http.request(method, url);
        for (k, v) in headers {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        let response = req.timeout(Duration::from_millis(timeout_ms)).send().await?;
        Ok(UpstreamResponse::from_reqwest(response))
    }

    /// Dispatch one OpenCode free-lane request through the Bun-shaped
    /// transport: BoringSSL ClientHello, Bun's HTTP/1.1 header layout, raw
    /// socket. The rest of the gateway keeps using [`Self::execute`].
    pub async fn execute_free_lane(
        &self,
        url: &str,
        headers: Vec<(String, String)>,
        body: Bytes,
        timeout_ms: u64,
        egress: &crate::upstream::bun::Egress,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let raw = crate::upstream::bun::post_via(
            url,
            &headers,
            body,
            Duration::from_millis(timeout_ms),
            egress,
        )
        .await
        .map_err(|error| {
            if crate::upstream::bun::is_egress_failure(&error) {
                UpstreamError::Egress(error.to_string())
            } else {
                UpstreamError::Transport(error.to_string())
            }
        })?;
        Ok(UpstreamResponse {
            status: reqwest::StatusCode::from_u16(raw.status)
                .unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
            headers: raw.headers,
            body: UpstreamBody::Stream(raw.body),
        })
    }
}

/// Parity: `normalizeOpenAIChatUrl`
/// (`open-sse/executors/default/urlNormalizers.ts`). A base that already
/// carries a chat path is used as-is; `.../v1` gains `/chat/completions`;
/// anything else gains `/v1/chat/completions`.
fn normalize_openai_chat_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/chat/completions") || b.ends_with("/responses") || b.ends_with("/chat") {
        b.to_string()
    } else if b.ends_with("/v1") {
        format!("{b}/chat/completions")
    } else {
        format!("{b}/v1/chat/completions")
    }
}

/// `requireCompatibleBaseUrl` parity (#13452): a `*-compatible-*` connection
/// with no `baseUrl` used to be sent to the real OpenAI/Anthropic API,
/// silently shipping the connection's own stored API key as a
/// Bearer/x-api-key token to a public third party instead of the operator's
/// intended local/self-hosted endpoint. Refuse instead. `provider` is embedded
/// in the error for operator debuggability only — it is never sent upstream.
pub fn require_compatible_base_url(provider: &str, base: Option<&str>) -> Result<(), ApiError> {
    if base.map(str::trim).unwrap_or_default().is_empty() {
        return Err(ApiError::new(
            500,
            format!(
                "provider node \"{provider}\" has no baseUrl — node missing or connection not hydrated"
            ),
        ));
    }
    Ok(())
}

/// Resolve the upstream URL + auth headers for (provider, model, stream).
#[allow(clippy::too_many_arguments)]
pub fn build_upstream_request(
    cfg: &Config,
    reg: &Registry,
    entry: &RegistryEntry,
    provider: &str,
    model: &str,
    stream: bool,
    key_override: Option<String>,
    base_override: Option<String>,
) -> Result<(String, Vec<(String, String)>), ApiError> {
    // Managed dashboard connections (key/base stored per provider) win over
    // static config; blanks never shadow the registry defaults.
    let resolved_base = base_override
        .filter(|b| !b.trim().is_empty())
        .or_else(|| cfg.base_url_for(reg, provider));
    // `requireCompatibleBaseUrl` parity (#13452): a `*-compatible-*` connection
    // with no `baseUrl` fails here rather than reach the public OpenAI/Anthropic
    // API carrying its own stored key. Statically registered non-compatible
    // providers keep their public default and get the generic error instead.
    let base = match resolved_base.as_deref().filter(|b| !b.trim().is_empty()) {
        Some(b) => b,
        None if entry.is_compatible => {
            return Err(require_compatible_base_url(provider, None).unwrap_err());
        }
        None => {
            return Err(ApiError::new(
                500,
                format!("no upstream configured for provider '{provider}'"),
            ))
        }
    };
    let base = base.trim_end_matches('/');

    let key = key_override
        .filter(|k| !k.is_empty())
        .or_else(|| cfg.api_key_for(provider));

    let mut headers: Vec<(String, String)> = Vec::new();
    match entry.format {
        Format::Claude => {
            headers.push(("content-type".into(), "application/json".into()));
            headers.push(("accept".into(), "application/json".into()));
            if let Some(k) = key {
                match entry.auth_header {
                    AuthHeader::XApiKey => headers.push(("x-api-key".into(), k)),
                    AuthHeader::Bearer => headers.push(("authorization".into(), format!("Bearer {k}"))),
                    _ => headers.push(("authorization".into(), format!("Bearer {k}"))),
                }
            }
            for (k, v) in &entry.extra_headers {
                headers.push((k.clone(), v.clone()));
            }
            // A sanitized custom chat path wins over the derived default.
            // `None` and the empty path are different cases: `None` keeps the
            // Claude-format `/messages` default, while an explicitly empty
            // path (the `custom-json` family) keeps the base URL verbatim. A
            // value that fails `sanitize_path` falls back to `/messages`
            // rather than erroring.
            let path = match entry.chat_path.as_deref() {
                None => "/messages".to_string(),
                Some("") => String::new(),
                Some(raw) => sanitize_path(raw).unwrap_or_else(|| "/messages".to_string()),
            };
            let mut url = format!("{base}{path}");
            if entry.url_suffix.is_empty() {
                // ensure trailing beta for anthropic-style providers handled by suffix
            } else {
                url.push_str(if url.contains('?') { "&" } else { "?" });
                url.push_str(entry.url_suffix.trim_start_matches('?'));
            }
            if stream {
                url.push_str(if url.contains('?') { "&" } else { "?" });
                url.push_str("stream=true");
            }
            Ok((url, headers))
        }
        Format::Gemini => {
            headers.push(("content-type".into(), "application/json".into()));
            if let Some(k) = key {
                headers.push(("x-goog-api-key".into(), k));
            }
            for (k, v) in &entry.extra_headers {
                headers.push((k.clone(), v.clone()));
            }
            let action = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
            let url = format!("{base}/models/{model}:{action}");
            Ok((url, headers))
        }
        Format::OpenAI | Format::OpenAIResponses => {
            headers.push(("content-type".into(), "application/json".into()));
            if let Some(k) = key {
                if entry.auth_header == AuthHeader::Bearer || entry.auth_header == AuthHeader::None {
                    headers.push(("authorization".into(), format!("Bearer {k}")));
                } else {
                    headers.push(("x-api-key".into(), k));
                }
            }
            for (k, v) in &entry.extra_headers {
                headers.push((k.clone(), v.clone()));
            }
            add_opencode_headers(provider, &mut headers);
            // The `openai-compatible-*` family carries a resolved apiType that
            // selects the full media/custom-json URL matrix. Static OpenAI
            // providers carry `StoredCompatApiType::None` (nothing stored), so
            // their existing normalization (…/v1 -> /chat/completions,
            // …/responses -> /responses) is preserved.
            if matches!(
                entry.compatible_api_type,
                StoredCompatApiType::Embeddings
                    | StoredCompatApiType::AudioTranscriptions
                    | StoredCompatApiType::AudioSpeech
                    | StoredCompatApiType::ImagesGenerations
                    | StoredCompatApiType::CustomJson
            ) {
                return Ok((
                    crate::registry::build_openai_compatible_url(
                        base,
                        entry.compatible_api_type,
                        entry.chat_path.as_deref(),
                    ),
                    headers,
                ));
            }
            if entry.format == Format::OpenAIResponses {
                match entry.chat_path.clone() {
                    Some(p) => Ok((format!("{base}{p}"), headers)),
                    None if base.ends_with("/responses") => Ok((base.to_string(), headers)),
                    None => Ok((format!("{base}/responses"), headers)),
                }
            } else {
                match entry.chat_path.clone() {
                    Some(p) => Ok((format!("{base}{p}"), headers)),
                    None => Ok((normalize_openai_chat_url(&base), headers)),
                }
            }
        }
    }
}

/// Extract status/body/error info from an upstream response into an ApiError.
pub fn upstream_error(status: u16, body: Option<Value>) -> ApiError {
    upstream_error_with_text(status, body, None)
}

/// Preserve a bounded plain-text upstream diagnostic when the provider does
/// not return the usual JSON error envelope. This keeps clients from seeing
/// only the unhelpful `upstream error <status>` fallback.
pub fn upstream_error_with_text(status: u16, body: Option<Value>, raw_text: Option<&str>) -> ApiError {
    let message = body
        .as_ref()
        .and_then(|b| {
            b.pointer("/error/message")
                .and_then(|m| m.as_str())
                .or_else(|| b.get("message").and_then(|m| m.as_str()))
                .map(str::to_string)
        })
        .or_else(|| {
            raw_text
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(|text| text.chars().take(500).collect::<String>())
        })
        .unwrap_or_else(|| format!("upstream error {status}"));
    ApiError::new(status, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::static_registry;

    fn cfg() -> Config {
        let dir = tempfile::tempdir().unwrap();
        unsafe { std::env::set_var("OMNIROUTE_DATA_DIR", dir.path().as_os_str()); }
        let mut c = Config::load(None).unwrap();
        unsafe { std::env::remove_var("OMNIROUTE_DATA_DIR"); }
        c.credentials.insert("anthropic".into(), crate::config::ProviderCredentials { api_key: Some("sk-ant".into()), ..Default::default() });
        c.credentials.insert("openai".into(), crate::config::ProviderCredentials { api_key: Some("sk-oai".into()), ..Default::default() });
        c.credentials.insert("gemini".into(), crate::config::ProviderCredentials { api_key: Some("g-key".into()), ..Default::default() });
        c
    }

    #[test]
    fn compatible_providers_require_a_base_url() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        // A compatible connection with no stored baseUrl never reaches the
        // public OpenAI/Anthropic API: registration keeps no base and the
        // executor refuses the request instead of shipping the stored key
        // upstream (#13452).
        reg.register_dynamic("openai-compatible-missing", None, None, None, vec!["m".into()]);
        let missing = reg.get("openai-compatible-missing").unwrap();
        assert!(missing.is_compatible);
        assert!(missing.base_url.is_empty());
        let err = build_upstream_request(
            &c, &reg, &missing, "openai-compatible-missing", "m", false, Some("sk-leak".into()), None,
        )
        .unwrap_err();
        assert_eq!(err.status, 500);
        assert_eq!(
            err.message,
            "provider node \"openai-compatible-missing\" has no baseUrl — node missing or connection not hydrated"
        );

        reg.register_dynamic("anthropic-compatible-blank", Some("   ".into()), None, None, vec![]);
        let blank = reg.get("anthropic-compatible-blank").unwrap();
        let err = build_upstream_request(
            &c, &reg, &blank, "anthropic-compatible-blank", "m", false, Some("sk-leak".into()), None,
        )
        .unwrap_err();
        assert_eq!(err.status, 500);
        assert!(!err.message.contains("sk-leak"));
        assert!(require_compatible_base_url("p", None).is_err());
        assert!(require_compatible_base_url("p", Some("   ")).is_err());
        assert!(require_compatible_base_url("p", Some("http://localhost:8080/v1")).is_ok());

        // A compatible connection with a real baseUrl keeps using it.
        reg.register_dynamic(
            "openai-compatible-local",
            Some("http://127.0.0.1:9999/v1".into()),
            None,
            None,
            vec!["m".into()],
        );
        let local = reg.get("openai-compatible-local").unwrap();
        let (url, _) = build_upstream_request(
            &c, &reg, &local, "openai-compatible-local", "m", false, Some("sk-x".into()), None,
        )
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:9999/v1/chat/completions");

        // Static providers are untouched: they keep the public-API default.
        let openai = reg.get("openai").unwrap();
        assert!(!openai.is_compatible);
        let (url, _) = build_upstream_request(&c, &reg, &openai, "openai", "gpt-4o", false, None, None).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
    }

    #[test]
    fn upstream_error_preserves_plain_text_diagnostic() {
        let error = upstream_error_with_text(400, None, Some("stream_options is only valid with stream=true"));
        assert_eq!(error.status, 400);
        assert_eq!(error.message, "stream_options is only valid with stream=true");
    }

    #[test]
    fn openai_url_and_bearer() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("openai").unwrap();
        let (url, headers) = build_upstream_request(&c, &reg, &e, "openai", "gpt-4o", false, None, None).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert!(headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer sk-oai"));
    }

    #[test]
    fn anthropic_url_suffix_and_headers() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("anthropic").unwrap();
        let (url, headers) = build_upstream_request(&c, &reg, &e, "anthropic", "claude-sonnet-4-5", true, None, None).unwrap();
        assert!(url.starts_with("https://api.anthropic.com/v1/messages"));
        assert!(url.contains("beta=true"));
        assert!(url.contains("stream=true"));
        assert!(headers.iter().any(|(k, v)| k == "x-api-key" && v == "sk-ant"));
        assert!(headers.iter().any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
    }

    #[test]
    fn gemini_url_shape() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("gemini").unwrap();
        let (url, headers) = build_upstream_request(&c, &reg, &e, "gemini", "gemini-2.5-flash", true, None, None).unwrap();
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
        assert!(headers.iter().any(|(k, v)| k == "x-goog-api-key" && v == "g-key"));

        let (url, _) = build_upstream_request(&c, &reg, &e, "gemini", "gemini-2.5-flash", false, None, None).unwrap();
        assert!(url.ends_with(":generateContent"));
    }

    #[test]
    fn compatible_custom_chat_path_wins_over_the_derived_default() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        reg.register_dynamic(
            "openai-compatible-deepinfra",
            Some("https://api.deepinfra.com/v1/openai".into()),
            None,
            Some("/v4/chat/completions".into()),
            vec![],
        );
        let e = reg.get("openai-compatible-deepinfra").unwrap();
        let (url, _) = build_upstream_request(&c, &reg, &e, "openai-compatible-deepinfra", "m", false, None, None).unwrap();
        assert_eq!(url, "https://api.deepinfra.com/v1/openai/v4/chat/completions");
    }

    #[test]
    fn compatible_invalid_custom_chat_path_falls_back_to_the_derived_default() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        // A relative path (missing the leading `/`) is rejected by
        // sanitize_path, so the entry carries no chat path and the request
        // falls back to the apiType-derived `/chat/completions`.
        reg.register_dynamic(
            "openai-compatible-no-slash",
            Some("https://gateway.example/api/v1".into()),
            None,
            Some("chat/completions".into()),
            vec![],
        );
        let e = reg.get("openai-compatible-no-slash").unwrap();
        assert_eq!(e.chat_path, None);
        let (url, _) = build_upstream_request(&c, &reg, &e, "openai-compatible-no-slash", "m", false, None, None).unwrap();
        assert_eq!(url, "https://gateway.example/api/v1/chat/completions");

        // `..` traversal is refused the same way.
        reg.register_dynamic(
            "openai-compatible-traversal",
            Some("https://gateway.example/api/v1".into()),
            None,
            Some("/../admin".into()),
            vec![],
        );
        let e = reg.get("openai-compatible-traversal").unwrap();
        assert_eq!(e.chat_path, None);
        let (url, _) = build_upstream_request(&c, &reg, &e, "openai-compatible-traversal", "m", false, None, None).unwrap();
        assert_eq!(url, "https://gateway.example/api/v1/chat/completions");

        // An empty stored chatPath rejects too (only a real path overrides).
        reg.register_dynamic(
            "openai-compatible-empty-path",
            Some("https://gateway.example/api/v1".into()),
            None,
            Some(String::new()),
            vec![],
        );
        let e = reg.get("openai-compatible-empty-path").unwrap();
        let (url, _) = build_upstream_request(&c, &reg, &e, "openai-compatible-empty-path", "m", false, None, None).unwrap();
        assert_eq!(url, "https://gateway.example/api/v1/chat/completions");
    }

    #[test]
    fn anthropic_compatible_custom_chat_path_replaces_messages() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        reg.register_dynamic(
            "anthropic-compatible-proxy",
            Some("https://proxy.example".into()),
            None,
            Some("/v1/messages".into()),
            vec![],
        );
        let e = reg.get("anthropic-compatible-proxy").unwrap();
        let (url, _) = build_upstream_request(&c, &reg, &e, "anthropic-compatible-proxy", "m", false, None, None).unwrap();
        assert_eq!(url, "https://proxy.example/v1/messages");
    }

    #[test]
    fn claude_code_compatible_default_path_still_wins_when_no_chat_path() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        // A real base is required (`requireCompatibleBaseUrl`, #13452); the
        // point of this test is the cc-family default /chat_completion path,
        // which must survive when the connection stores no custom chatPath.
        reg.register_dynamic(
            "anthropic-compatible-cc-no-path",
            Some("https://cc-relay.example".into()),
            None,
            None,
            vec![],
        );
        let e = reg.get("anthropic-compatible-cc-no-path").unwrap();
        let (url, _) = build_upstream_request(&c, &reg, &e, "anthropic-compatible-cc-no-path", "m", false, None, None).unwrap();
        assert!(url.starts_with("https://cc-relay.example/chat_completion"));
        assert!(url.contains("beta=true"));
    }

    #[test]
    fn chat_url_normalization_matches_the_original() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("openai").unwrap();
        // full-path bases pass through untouched (glm/perplexity/doubao shape)
        let (url, _) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false,
            None, Some("https://api.z.ai/api/coding/paas/v4/chat/completions".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.z.ai/api/coding/paas/v4/chat/completions");
        // .../v1 gains /chat/completions
        let (url, _) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false,
            None, Some("https://api.openai.com/v1/".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        // bare hosts gain /v1/chat/completions
        let (url, _) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false,
            None, Some("https://api.dify.ai".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.dify.ai/v1/chat/completions");
    }

    #[test]
    fn managed_overrides_win_and_blanks_fall_through() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("openai").unwrap();
        // managed key/base replace the static config
        let (url, headers) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false,
            Some("sk-managed".into()), Some("https://proxy.local/v1/".into()),
        )
        .unwrap();
        assert_eq!(url, "https://proxy.local/v1/chat/completions");
        assert!(headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer sk-managed"));
        // blank overrides never shadow the registry defaults
        let (url, headers) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false,
            Some("".into()), Some("  ".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert!(headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer sk-oai"));
    }

    #[test]
    fn opencode_go_synthesizes_required_session_headers() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("opencode-go").unwrap();
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "opencode-go", "glm-5.2", false, Some("sk-test".into()), None,
        )
        .unwrap();
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        let session = header("x-opencode-session").unwrap();
        let request = header("x-opencode-request").unwrap();
        assert!(session.starts_with("ses_") && session.len() >= 16);
        assert!(request.starts_with("msg_") && request.len() == 30);
        for name in SESSION_HEADER_NAMES {
            assert_eq!(header(name), Some(session), "{name}");
        }
        assert_eq!(header("x-opencode-client"), Some("cli"));
        assert_eq!(header("x-opencode-project"), Some("global"));
        assert_eq!(header("user-agent"), Some(OFFICIAL_USER_AGENT));
    }

    #[test]
    fn opencode_inference_headers_omit_the_go_request_id() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("opencode").unwrap();
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "opencode", "deepseek-v4.1-flash-free", true, Some("public".into()), None,
        )
        .unwrap();
        let header = |name: &str| headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        let session = header("x-opencode-session").unwrap();
        assert!(session.starts_with("ses_") && session.len() >= 16);
        for name in SESSION_HEADER_NAMES {
            assert_eq!(header(name), Some(session), "{name}");
        }
        assert_eq!(header("x-opencode-project"), Some("global"));
        assert_eq!(header("x-opencode-request"), None);
    }

    #[test]
    fn compatible_media_and_custom_json_api_types_reach_their_paths() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("openai").unwrap();
        let build = |api_type: StoredCompatApiType, chat_path: Option<&str>, base_override: Option<&str>| {
            let mut entry = (*e).clone();
            entry.compatible_api_type = api_type;
            entry.chat_path = chat_path.map(str::to_string);
            let base = base_override.map(str::to_string);
            build_upstream_request(&c, &reg, &entry, "openai", "m", false, None, base)
                .unwrap()
                .0
        };
        assert_eq!(
            build(
                StoredCompatApiType::Embeddings,
                None,
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/embeddings"
        );
        assert_eq!(
            build(
                StoredCompatApiType::AudioTranscriptions,
                None,
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/audio/transcriptions"
        );
        assert_eq!(
            build(
                StoredCompatApiType::AudioSpeech,
                None,
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/audio/speech"
        );
        assert_eq!(
            build(
                StoredCompatApiType::ImagesGenerations,
                None,
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/images/generations"
        );
        // custom-json keeps the operator's own path and query
        assert_eq!(
            build(
                StoredCompatApiType::CustomJson,
                None,
                Some("https://relay.example/gateway/complete?version=2"),
            ),
            "https://relay.example/gateway/complete?version=2"
        );
        // a sanitized custom chat path wins over the derived default
        assert_eq!(
            build(
                StoredCompatApiType::Embeddings,
                Some("/my/embed"),
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/my/embed"
        );
        // an invalid custom chat path falls back to the derived default
        assert_eq!(
            build(
                StoredCompatApiType::Embeddings,
                Some("../etc/passwd"),
                Some("https://relay.example/v1")
            ),
            "https://relay.example/v1/embeddings"
        );
        // static OpenAI providers (nothing stored) still get the normalizer,
        // not the media matrix
        assert_eq!(
            build(
                StoredCompatApiType::None,
                None,
                Some("https://api.dify.ai")
            ),
            "https://api.dify.ai/v1/chat/completions"
        );
    }
}
