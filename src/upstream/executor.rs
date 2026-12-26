//! Upstream HTTP execution (parity: `open-sse/executors/base.ts` +
//! provider-specific URL/header builders in `open-sse/config/providers/shared.ts`).

use crate::config::Config;
use crate::errors::ApiError;
use crate::registry::{
    sanitize_path, AuthHeader, Format, Registry, RegistryEntry, StoredCompatApiType,
};
use bytes::Bytes;
use futures::stream::BoxStream;
use futures::StreamExt;
use reqwest::{Client, Method};
use serde_json::Value;
use std::time::Duration;

/// Identity of this gateway on the wire. It is not decorative: Cloudflare in
/// front of some providers answers `403 error code: 1010` to a request with no
/// User-Agent, so every dispatch client must always send one. The opencode
/// lanes override it with their official client string; every other provider
/// relies on this default.
pub const DEFAULT_USER_AGENT: &str = concat!("omniroute-rust/", env!("CARGO_PKG_VERSION"));

/// Idle-connection pool caps for dispatch clients. reqwest's defaults
/// (unlimited idle per host, 90s) are sized for a browser-like client
/// talking to a few hosts; this gateway holds one client per proxy
/// entry (up to 256 cached) plus plan clients, each pooling TLS
/// connections with their read buffers. Uncapped, a burst across many
/// providers/proxies left hundreds of idle connections resident long
/// after the traffic that opened them. A per-proxy client serves one
/// exit to a handful of provider hosts, so 2 idle per host keeps the
/// hot path warm; the shared direct client gets 32, sized against
/// the inbound cap (512) and per-provider concurrency: a burst of
/// parallel agent turns to one provider otherwise churned TCP+TLS
/// handshakes because only 8 connections survived idle. 30s idle
/// still covers back-to-back agent turns without hoarding sockets.
pub const DIRECT_POOL_MAX_IDLE_PER_HOST: usize = 32;
pub const PROXY_POOL_MAX_IDLE_PER_HOST: usize = 4;
pub const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Failed upstream dispatch.
#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error(transparent)]
    Reqwest(#[from] reqwest::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Transport(String),
    #[error("upstream body exceeded the {limit}-byte limit")]
    BodyTooLarge { limit: usize },
}

/// ApiError code carried by a connect-phase transport failure
/// (see [`UpstreamError::is_connect_phase`]): the request
/// provably never reached the upstream, so every lane treats
/// it as a local failure — it rotates to a sibling and never
/// overwrites a dispatched sibling verdict (quota above all).
pub const CONNECT_PHASE_CODE: &str = "upstream_connect_failed";

impl UpstreamError {
    /// True when the request provably never reached the upstream
    /// (connect/DNS/proxy-setup phase), so replaying a non-idempotent
    /// create on a sibling account cannot duplicate it.
    pub fn is_connect_phase(&self) -> bool {
        match self {
            Self::Reqwest(e) => e.is_connect(),
            Self::Transport(msg) => {
                msg.starts_with("proxy connect failed")
                    || msg.starts_with("proxy CONNECT refused")
                    || msg.starts_with("proxy CONNECT timed out")
                    || msg.starts_with("proxy closed during CONNECT")
                    || msg.starts_with("proxy CONNECT response too large")
                    || msg.starts_with("tunnel handshake failed")
                    || msg.starts_with("tunnel request build failed")
                    || msg.starts_with("invalid proxy URL")
                    || msg.starts_with("invalid target URL")
                    || msg.starts_with("proxy scheme")
                    || msg.starts_with("proxy URL has no")
                    || msg.starts_with("target URL has no")
                    || msg.contains("resolves to an internal address")
            }
            _ => false,
        }
    }
}


/// Cap for a non-2xx diagnostic body. Error envelopes are small; anything
/// past this is truncated with a marker (see `error_text`) rather than
/// buffered whole, so a hostile or broken upstream cannot OOM the gateway
/// with an error page.
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// Cap for a buffered non-stream success body (chat JSON, model listings).
/// Aligned with the inbound request cap; streaming bodies are not buffered
/// and are bounded per SSE event instead (`crate::sse`).
pub const MAX_SUCCESS_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Cap for catalog/discovery payloads (models.dev, provider listings).
pub const MAX_CATALOG_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Cap for small JSON control payloads (OAuth tokens, usage, project ids).
pub const MAX_CONTROL_BODY_BYTES: usize = 256 * 1024;

/// Read a byte stream into memory, refusing past `limit` bytes. The check
/// runs before each append, so retention stays within `limit` plus the one
/// in-flight transport chunk; exceeding the cap is an error, never a
/// silently truncated body a caller might parse as valid.
async fn read_stream_capped(
    mut stream: BoxStream<'static, std::io::Result<Bytes>>,
    limit: usize,
) -> Result<Bytes, UpstreamError> {
    let mut buf = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if chunk.len() > limit.saturating_sub(buf.len()) {
            return Err(UpstreamError::BodyTooLarge { limit });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(buf))
}

/// Read a byte stream keeping at most `limit` bytes, for error diagnostics:
/// the attempt has already failed on status, so a truncated diagnostic with
/// an explicit marker is more useful than discarding the status. A read
/// error still propagates — it is not an empty body.
async fn read_stream_truncated(
    mut stream: BoxStream<'static, std::io::Result<Bytes>>,
    limit: usize,
) -> Result<String, UpstreamError> {
    let mut buf = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let room = limit.saturating_sub(buf.len());
        if chunk.len() > room {
            buf.extend_from_slice(&chunk[..room]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if truncated {
        text.push_str(&format!(
            "\n[truncated: upstream error body exceeded {limit} bytes]"
        ));
    }
    Ok(text)
}


/// Decode an upstream text body honouring its declared charset.
/// Lossy UTF-8 turned an iso-8859-1 reply into replacement-char
/// mojibake behind a 200, and a UTF-16/BOM reply into a 502 parse
/// failure. Supported: utf-8 (BOM stripped, strict), utf-16le/be
/// (declared or BOM-sniffed), iso-8859-1 / windows-1252, us-ascii.
/// An unknown declared charset is an honest error, never mojibake.
pub fn decode_upstream_text(
    bytes: &[u8],
    content_type: Option<&str>,
) -> Result<String, UpstreamError> {
    let charset = content_type.and_then(|ct| {
        ct.split(';').skip(1).find_map(|param| {
            let (name, value) = param.split_once('=')?;
            name.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| value.trim().trim_matches('"').to_ascii_lowercase())
        })
    });
    let decode_utf16 = |bytes: &[u8], little_endian: bool| -> Result<String, UpstreamError> {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| {
                if little_endian {
                    u16::from_le_bytes([pair[0], pair[1]])
                } else {
                    u16::from_be_bytes([pair[0], pair[1]])
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|_| {
            UpstreamError::Transport("upstream body is not valid UTF-16".to_string())
        })
    };
    match charset.as_deref() {
        Some("utf-16") | Some("utf-16le") => {
            let body = bytes.strip_prefix(&[0xFF, 0xFE]).unwrap_or(bytes);
            // A BE BOM under a generic utf-16 label wins.
            if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                return decode_utf16(body, false);
            }
            decode_utf16(body, true)
        }
        Some("utf-16be") => {
            let body = bytes.strip_prefix(&[0xFE, 0xFF]).unwrap_or(bytes);
            decode_utf16(body, false)
        }
        Some("iso-8859-1") | Some("latin1") | Some("iso8859-1") | Some("iso_8859-1") => {
            Ok(bytes.iter().map(|b| *b as char).collect())
        }
        Some("windows-1252") | Some("cp1252") => Ok(bytes
            .iter()
            .map(|b| match b {
                0x80 => '\u{20AC}',
                0x82 => '\u{201A}',
                0x83 => '\u{0192}',
                0x84 => '\u{201E}',
                0x85 => '\u{2026}',
                0x86 => '\u{2020}',
                0x87 => '\u{2021}',
                0x88 => '\u{02C6}',
                0x89 => '\u{2030}',
                0x8A => '\u{0160}',
                0x8B => '\u{2039}',
                0x8C => '\u{0152}',
                0x8E => '\u{017D}',
                0x91 => '\u{2018}',
                0x92 => '\u{2019}',
                0x93 => '\u{201C}',
                0x94 => '\u{201D}',
                0x95 => '\u{2022}',
                0x96 => '\u{2013}',
                0x97 => '\u{2014}',
                0x98 => '\u{02DC}',
                0x99 => '\u{2122}',
                0x9A => '\u{0161}',
                0x9B => '\u{203A}',
                0x9C => '\u{0153}',
                0x9E => '\u{017E}',
                0x9F => '\u{0178}',
                _ => *b as char,
            })
            .collect()),
        Some("us-ascii") | Some("ascii") => {
            if bytes.iter().all(|b| b.is_ascii()) {
                Ok(bytes.iter().map(|b| *b as char).collect())
            } else {
                Err(UpstreamError::Transport(
                    "upstream body is not valid US-ASCII".to_string(),
                ))
            }
        }
        Some("utf-8") | Some("utf8") => {
            let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            String::from_utf8(body.to_vec()).map_err(|_| {
                UpstreamError::Transport("upstream body is not valid UTF-8".to_string())
            })
        }
        Some(other) => Err(UpstreamError::Transport(format!(
            "upstream declared unsupported charset {other}"
        ))),
        None => {
            // Undeclared: BOM sniffing, else lossy UTF-8 (the
            // historical behaviour for unlabelled bodies).
            if let Some(body) = bytes.strip_prefix(&[0xFF, 0xFE]) {
                return decode_utf16(body, true);
            }
            if let Some(body) = bytes.strip_prefix(&[0xFE, 0xFF]) {
                return decode_utf16(body, false);
            }
            let body = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            Ok(String::from_utf8_lossy(body).into_owned())
        }
    }
}

/// Bounded text read for a bare `reqwest::Response` (catalog, OAuth, usage
/// and other fetches that bypass `UpstreamResponse`). Same contract as
/// `UpstreamResponse::text_capped`: over-cap and read errors are errors.
pub async fn read_response_text_capped(
    response: reqwest::Response,
    limit: usize,
) -> Result<String, UpstreamError> {
    if response.content_length().is_some_and(|len| len > limit as u64) {
        return Err(UpstreamError::BodyTooLarge { limit });
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let stream = Box::pin(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|e| std::io::Error::other(e.to_string()))),
    );
    let bytes = read_stream_capped(stream, limit).await?;
    decode_upstream_text(&bytes, content_type.as_deref())
}

/// Truncating variant of [`read_response_text_capped`] for error bodies.
pub async fn read_response_error_text(
    response: reqwest::Response,
    limit: usize,
) -> Result<String, UpstreamError> {
    let stream = Box::pin(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|e| std::io::Error::other(e.to_string()))),
    );
    read_stream_truncated(stream, limit).await
}

// ---------- `_omnirouteForceResponsesUpstream` ----------
//
// Parity: `open-sse/executors/forceResponsesUpstream.ts`. The motivating bug is
// a Responses-shaped request carrying MCP (`namespace`) or `tool_search*` tools:
// downgrading it to `/chat/completions` loses Codex's deferred tool discovery, so
// MCP namespaces never reach the model and `apply_patch` is mishandled.

/// Should this request be served over the native `/responses` surface?
///
/// `api_type` must be the **raw** operator setting, not
/// `RegistryEntry::compatible_api_type`: the latter normalises "unset" to `Chat`,
/// which would make the chat opt-out fire for every connection that left
/// `apiType` blank and silently disable the feature.
pub fn should_force_responses_upstream(
    provider: &str,
    is_compatible: bool,
    api_type: Option<&str>,
    body: &Value,
) -> bool {
    use crate::registry::get_openai_compatible_type;

    // Only custom compatible endpoints are eligible (short-slug ids
    // included; the entry flag, not the id spelling, decides).
    if !is_compatible {
        return false;
    }
    // Objects only — arrays and null are not records.
    if !body.is_object() {
        return false;
    }
    // Already Responses: nothing to force.
    let stored = api_type
        .map(StoredCompatApiType::from_raw)
        .unwrap_or(StoredCompatApiType::None);
    if get_openai_compatible_type(provider, stored) == StoredCompatApiType::Responses {
        return false;
    }
    // The operator explicitly chose the chat wire; do not second-guess it — the
    // standard namespace->flatten path handles namespace tools on chat backends.
    if api_type
        .map(str::trim)
        .is_some_and(|t| t.eq_ignore_ascii_case("chat"))
    {
        return false;
    }
    // Responses-shaped: at least one of these keys present (`null` counts, as it
    // does for JS `!== undefined`).
    let responses_shaped = [
        "input",
        "previous_response_id",
        "max_output_tokens",
        "reasoning",
    ]
    .iter()
    .any(|key| body.get(*key).is_some());
    if !responses_shaped {
        return false;
    }
    // An MCP namespace or a `tool_search*` tool is the trigger.
    body.get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().any(|tool| {
                let Some(kind) = tool.get("type").and_then(Value::as_str) else {
                    return false;
                };
                kind == "namespace" || kind.starts_with("tool_search")
            })
        })
}

/// The format to substitute, or `None` to leave the entry alone.
///
/// Parity: `withForcedResponsesUpstream` (`forceResponsesUpstream.ts:58-71`),
/// including `chatPath` precedence — an operator-set `chat_path` returns before
/// the format default is even considered (`default.ts:193`).
pub fn with_forced_responses_upstream(
    entry: &RegistryEntry,
    provider: &str,
    api_type: Option<&str>,
    body: &Value,
    operator_forced: bool,
) -> Option<Format> {
    let forced = operator_forced || should_force_responses_upstream(provider, entry.is_compatible, api_type, body);
    if !forced {
        return None;
    }
    if entry.chat_path.is_some() {
        return None;
    }
    Some(Format::OpenAIResponses)
}

/// One upstream response.
///
/// The call sites only need the status, the headers, the body as text/bytes, or
/// the body as a byte stream, so those are the four accessors.
/// The body of an upstream reply.
///
/// Ordinary replies carry the transport's own body. A synthesised reply - the
/// SSE sniff re-emits the bytes it already read and chains the rest of the
/// stream onto them - cannot be expressed as a `reqwest::Response`, so both
/// shapes share one enum and the accessors below stay identical for callers.
pub enum UpstreamBody {
    /// The transport's own body.
    Transport(Box<reqwest::Response>),
    /// A stream this gateway built: a replayed prefix plus the remaining
    /// transport chunks.
    Stream(BoxStream<'static, std::io::Result<Bytes>>),
}

impl UpstreamBody {
    async fn bytes_capped(self, limit: usize) -> Result<Bytes, UpstreamError> {
        if let Self::Transport(response) = &self {
            if response.content_length().is_some_and(|len| len > limit as u64) {
                return Err(UpstreamError::BodyTooLarge { limit });
            }
        }
        read_stream_capped(self.bytes_stream(), limit).await
    }

    async fn error_text(self, limit: usize) -> Result<String, UpstreamError> {
        read_stream_truncated(self.bytes_stream(), limit).await
    }

    fn bytes_stream(self) -> BoxStream<'static, std::io::Result<Bytes>> {
        match self {
            Self::Transport(response) => Box::pin(
                response
                    .bytes_stream()
                    .map(|chunk| chunk.map_err(|error| std::io::Error::other(error.to_string()))),
            ),
            Self::Stream(stream) => stream,
        }
    }
}

pub struct UpstreamResponse {
    status: reqwest::StatusCode,
    headers: reqwest::header::HeaderMap,
    body: UpstreamBody,
}

// `Debug` by hand so tests can `unwrap_err()` a `Result<UpstreamResponse, _>`
// without dragging a live response body into a panic message.
impl std::fmt::Debug for UpstreamResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamResponse")
            .field("status", &self.status)
            .finish()
    }
}

impl UpstreamResponse {
    pub(crate) fn from_reqwest(response: reqwest::Response) -> Self {
        Self {
            status: response.status(),
            headers: response.headers().clone(),
            body: UpstreamBody::Transport(Box::new(response)),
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

    /// Some subscription proxies omit/mislabel the SSE content type. Inspect
    /// only the first line, retaining every byte and the rest of the stream.
    pub async fn sniff_sse(self) -> Result<Self, UpstreamError> {
        let status = self.status;
        let mut headers = self.headers.clone();
        let mut stream = self.bytes_stream();
        // Inspect at most the first 512 bytes / first line. A single
        // transport chunk can be far larger than that, so only the needed
        // slice is copied into the prefix and the remainder is chained back
        // untouched instead of being buffered whole.
        let mut prefix = Vec::new();
        let mut rest: Option<Bytes> = None;
        while prefix.len() < 512 && !prefix.contains(&b'\n') {
            let Some(chunk) = stream.next().await else { break; };
            let chunk = chunk?;
            let want = (512 - prefix.len()).min(
                chunk
                    .iter()
                    .position(|b| *b == b'\n')
                    .map(|pos| pos + 1)
                    .unwrap_or(chunk.len()),
            );
            prefix.extend_from_slice(&chunk[..want]);
            if want < chunk.len() {
                rest = Some(chunk.slice(want..));
                break;
            }
        }
        let start = String::from_utf8_lossy(&prefix);
        let start = start.trim_start_matches('\u{feff}').trim_start();
        if start.starts_with("data:") || start.starts_with("event:") || start.starts_with(':') {
            headers.insert(reqwest::header::CONTENT_TYPE, reqwest::header::HeaderValue::from_static("text/event-stream"));
        }
        let first = futures::stream::once(async move { Ok(Bytes::from(prefix)) });
        let replay = match rest {
            Some(bytes) => Box::pin(
                first.chain(futures::stream::once(async move { Ok(bytes) })).chain(stream),
            ) as BoxStream<'static, std::io::Result<Bytes>>,
            None => Box::pin(first.chain(stream)),
        };
        Ok(Self { status, headers, body: UpstreamBody::Stream(replay) })
    }

    /// Read the whole body as text (lossy on invalid UTF-8, like reqwest's
    /// `text` for the JSON/SSE payloads this gateway consumes), capped at
    /// [`MAX_SUCCESS_BODY_BYTES`]. Over-cap is an error, not a truncation.
    pub async fn text(self) -> Result<String, UpstreamError> {
        self.text_capped(MAX_SUCCESS_BODY_BYTES).await
    }

    /// [`text`](Self::text) with an explicit cap for smaller payloads
    /// (OAuth tokens, discovery listings).
    pub async fn text_capped(self, limit: usize) -> Result<String, UpstreamError> {
        let content_type = self
            .headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = self.body.bytes_capped(limit).await?;
        decode_upstream_text(&bytes, content_type.as_deref())
    }

    /// Read a non-2xx diagnostic body, truncating past
    /// [`MAX_ERROR_BODY_BYTES`] with an explicit marker. Read errors
    /// propagate; they are never an empty body.
    pub async fn error_text(self) -> Result<String, UpstreamError> {
        self.body.error_text(MAX_ERROR_BODY_BYTES).await
    }

    /// Read the whole body as bytes, capped at [`MAX_SUCCESS_BODY_BYTES`].
    pub async fn bytes(self) -> Result<Bytes, UpstreamError> {
        self.body.bytes_capped(MAX_SUCCESS_BODY_BYTES).await
    }

    /// Stream the body as byte chunks. Transport errors surface as
    /// `std::io::Error` so the SSE pumps handle them uniformly.
    pub fn bytes_stream(self) -> BoxStream<'static, std::io::Result<Bytes>> {
        self.body.bytes_stream()
    }
}

pub struct UpstreamClient {
    http: std::sync::RwLock<Client>,
    connect_timeout_ms: std::sync::RwLock<u64>,
    request_timeout_ms: std::sync::RwLock<u64>,
}

/// The concrete way one dispatch leaves this host, after egress resolution.
///
/// reqwest bakes a proxy into the `Client`, not the request, so a proxied exit
/// is a *different* `Client` — the one the pool built and cached for that entry
/// (`ProxyPool::client_for`). `Direct` is the ordinary client and the
/// pre-proxy behaviour, unchanged.
pub enum Exit {
    /// Dial from this host's own address (ambient/direct tier).
    Direct,
    /// Send through the pool entry's pinned client. `url_override` is set only
    /// on the CfWorker path, where the request targets the worker relay and the
    /// real upstream origin rides in `CF_WORKER_TARGET_HEADER`.
    Pinned {
        client: Client,
        url_override: Option<String>,
        egress_key: String,
        /// HTTP(S) CONNECT proxy URL, when this exit tunnels. reqwest only
        /// CONNECTs for https targets and sends absolute-form for http, so
        /// an http target through a CONNECT proxy needs the manual tunnel
        /// in `execute_via`.
        tunnel_url: Option<String>,
    },
}

impl Exit {
    /// True when this exit goes through a proxy (never direct).
    pub fn is_direct(&self) -> bool {
        matches!(self, Self::Direct)
    }

    /// The throttle identity: the exit IP's bucket key, or `None` for a direct
    /// dial (which keeps its existing provider-keyed limits).
    pub fn throttle_key(&self) -> Option<&str> {
        match self {
            Self::Direct => None,
            Self::Pinned { egress_key, .. } => Some(egress_key.as_str()),
        }
    }
}

// OpenCode id/header shapes live in crate::opencode_free (one
// counter clock): a second copy here minted ids from a separate
// per-millisecond counter, so the two subsystems could emit
// colliding (timestamp, counter) prefixes in the same millisecond.

fn add_opencode_headers(provider: &str, headers: &mut Vec<(String, String)>) {
    if !matches!(provider, "opencode" | "opencode-zen" | "opencode-go") {
        return;
    }
    // The official client sends one session id under four names. The free
    // tier decodes the first 12 hex characters as an inverted timestamp
    // (`ses_` descending, `msg_` ascending); a random UUID is refused with
    // 403 FreeTierError even when every header is present.
    let session = crate::opencode_free::new_session_id();
    crate::opencode_free::set_session_headers(headers, &session);
    headers.push(("x-opencode-client".into(), "cli".into()));
    headers.push(("x-opencode-project".into(), "global".into()));
    headers.push(("user-agent".into(), crate::opencode_free::OFFICIAL_USER_AGENT.into()));
    if provider == "opencode-go" {
        // The Go surface expects the ascending message id; the inference
        // surface rejects the header's mere presence.
        headers.push(("x-opencode-request".into(), crate::opencode_free::new_request_id()));
    }
}


/// Drop hop-by-hop headers (and anything a `Connection:` token
/// names) from an outbound header list. They describe one hop's
/// framing, not the origin request; forwarding a caller's
/// `transfer-encoding`/`connection: x-...` through reqwest or the
/// tunnel is a smuggling/confusion shape. `host` is left to the
/// caller here (the relay path sets it deliberately); the tunnel
/// strips it separately.
pub(crate) fn strip_hop_by_hop(headers: Vec<(String, String)>) -> Vec<(String, String)> {
    let tokens: Vec<String> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
        .flat_map(|(_, value)| {
            value
                .split(',')
                .map(|token| token.trim().to_ascii_lowercase())
                .collect::<Vec<_>>()
        })
        .collect();
    headers
        .into_iter()
        .filter(|(name, _)| {
            let lower = name.to_ascii_lowercase();
            !matches!(
                lower.as_str(),
                "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "upgrade"
            ) && !tokens.contains(&lower)
        })
        .collect()
}

/// Wrap a tunnel body stream in the request's overall deadline. The
/// reqwest path's timeout covers the body read; the manual tunnel
/// returned after headers, so a trickling origin could hold the
/// dispatch (and its concurrency permit) forever. Past the deadline
/// the stream yields one `TimedOut` error and ends.
fn deadline_stream(
    stream: BoxStream<'static, std::io::Result<Bytes>>,
    deadline: tokio::time::Instant,
) -> BoxStream<'static, std::io::Result<Bytes>> {
    Box::pin(futures::stream::unfold(
        (stream, false),
        move |(mut stream, done)| async move {
            if done {
                return None;
            }
            match tokio::time::timeout_at(deadline, stream.next()).await {
                Ok(Some(item)) => Some((item, (stream, false))),
                Ok(None) => None,
                Err(_) => Some((
                    Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "proxy CONNECT body timed out",
                    )),
                    (stream, true),
                )),
            }
        },
    ))
}

/// Decode a tunnel response body the way reqwest would have: the
/// tunnel advertises `gzip, br`, so it must stream-decode both and
/// drop the now-wrong `content-encoding`/`content-length`. An
/// encoding we cannot decode is an error, never identity-labelled
/// compressed bytes handed to the JSON/SSE parsers.
fn decode_tunnel_body(
    encoding: Option<&str>,
    stream: BoxStream<'static, std::io::Result<Bytes>>,
) -> Result<BoxStream<'static, std::io::Result<Bytes>>, UpstreamError> {
    use tokio_util::io::{ReaderStream, StreamReader};
    let Some(encoding) = encoding.map(str::trim).filter(|e| !e.is_empty()) else {
        return Ok(stream);
    };
    let reader = StreamReader::new(stream);
    let decoded: BoxStream<'static, std::io::Result<Bytes>> =
        if encoding.eq_ignore_ascii_case("gzip") || encoding.eq_ignore_ascii_case("x-gzip") {
            Box::pin(ReaderStream::new(
                async_compression::tokio::bufread::GzipDecoder::new(
                    tokio::io::BufReader::new(reader),
                ),
            ))
        } else if encoding.eq_ignore_ascii_case("br") {
            Box::pin(ReaderStream::new(
                async_compression::tokio::bufread::BrotliDecoder::new(
                    tokio::io::BufReader::new(reader),
                ),
            ))
        } else if encoding.eq_ignore_ascii_case("identity") {
            Box::pin(ReaderStream::new(reader))
        } else {
            return Err(UpstreamError::Transport(format!(
                "upstream sent unsupported content-encoding '{encoding}' through CONNECT tunnel"
            )));
        };
    Ok(decoded)
}

/// HTTP target through an HTTP CONNECT proxy. reqwest sends absolute-form
/// for http targets instead of CONNECT, which CONNECT-only proxies refuse;
/// tunnel explicitly, then speak HTTP/1.1 over the tunnel with hyper.
async fn connect_tunnel_send(
    proxy_url: &str,
    target_url: &str,
    method: Method,
    headers: Vec<(String, String)>,
    body: Option<Bytes>,
    timeout_ms: u64,
    connect_timeout_ms: u64,
) -> Result<UpstreamResponse, UpstreamError> {
    use http_body_util::{BodyExt as _, Full};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let proxy = reqwest::Url::parse(proxy_url)
        .map_err(|e| UpstreamError::Transport(format!("invalid proxy URL: {e}")))?;
    // This manual tunnel dials the proxy over plain TCP. An `https://`
    // proxy expects TLS first, so tunnelling to it here would send the
    // CONNECT (and the Basic proxy credentials) in cleartext to an
    // endpoint that cannot even parse them. Refuse instead of leaking.
    if proxy.scheme() != "http" {
        return Err(UpstreamError::Transport(format!(
            "proxy scheme '{}' cannot tunnel an http target here; use an http:// CONNECT proxy for http upstreams",
            proxy.scheme()
        )));
    }
    let target = reqwest::Url::parse(target_url)
        .map_err(|e| UpstreamError::Transport(format!("invalid target URL: {e}")))?;
    let proxy_host = proxy
        .host_str()
        .ok_or_else(|| UpstreamError::Transport("proxy URL has no host".into()))?
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_string();
    let proxy_port = proxy
        .port_or_known_default()
        .ok_or_else(|| UpstreamError::Transport("proxy URL has no port".into()))?;
    let target_host = target
        .host_str()
        .ok_or_else(|| UpstreamError::Transport("target URL has no host".into()))?
        .to_string();
    let target_port = target.port_or_known_default().unwrap_or(80);
    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };
    // timeout_ms == 0 means no total-lifetime cap: the caller governs
    // the stream with its own idle/readiness timers (a total cap here
    // killed healthy long streams mid-flight).
    let timeout = if timeout_ms == 0 {
        Duration::from_secs(86_400)
    } else {
        Duration::from_millis(timeout_ms)
    };
    // Tunnel setup gets the connect budget, not the whole request budget:
    // a proxy trickling its CONNECT head byte by byte must not hold the
    // dispatch for the (minutes-long) streaming timeout.
    let setup_timeout = Duration::from_millis(connect_timeout_ms.max(1)).min(timeout);
    let setup = async {
        let mut stream = tokio::net::TcpStream::connect((proxy_host.as_str(), proxy_port))
            .await
            .map_err(|e| UpstreamError::Transport(format!("proxy connect failed: {e}")))?;
        let mut request = format!(
            "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
        );
        if !proxy.username().is_empty() || proxy.password().is_some() {
            use base64::Engine as _;
            let mut credentials = crate::percent_decode_bytes(proxy.username(), false);
            credentials.push(b':');
            credentials.extend(crate::percent_decode_bytes(
                proxy.password().unwrap_or_default(),
                false,
            ));
            request.push_str(&format!(
                "Proxy-Authorization: Basic {}\r\n",
                base64::engine::general_purpose::STANDARD.encode(credentials)
            ));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        // Read the CONNECT response head; a tunnel has no body.
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 {
                return Err(UpstreamError::Transport(
                    "proxy CONNECT response too large".into(),
                ));
            }
            let read = stream.read(&mut byte).await?;
            if read == 0 {
                return Err(UpstreamError::Transport(
                    "proxy closed during CONNECT".into(),
                ));
            }
            head.push(byte[0]);
        }
        let status_line = String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or_default()
            .to_string();
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if !(200..300).contains(&status) {
            return Err(UpstreamError::Transport(format!(
                "proxy CONNECT refused with HTTP {status}"
            )));
        }
        let io = hyper_util::rt::TokioIo::new(stream);
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(io)
                .await
                .map_err(|e| UpstreamError::Transport(format!("tunnel handshake failed: {e}")))?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok::<_, UpstreamError>(sender)
    };
    let mut sender = tokio::time::timeout(setup_timeout, setup)
        .await
        .map_err(|_| UpstreamError::Transport("proxy CONNECT timed out".into()))??;
    let body_deadline = tokio::time::Instant::now() + timeout;
    let work = async move {
        let path = if target.query().is_some() {
            format!("{}?{}", target.path(), target.query().unwrap_or_default())
        } else if target.path().is_empty() {
            "/".to_string()
        } else {
            target.path().to_string()
        };
        let mut builder = hyper::Request::builder()
            .method(method.as_str())
            .uri(path)
            .header(hyper::header::HOST, &authority);
        // Headers named by a `Connection:` token are hop-by-hop too:
        // a caller (or a registry extra header) naming e.g.
        // `Connection: x-api-key` must not smuggle that header past
        // the fixed list below into a different hop's semantics.
        let connection_tokens: Vec<String> = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("connection"))
            .flat_map(|(_, value)| {
                value
                    .split(',')
                    .map(|token| token.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut has_user_agent = false;
        let mut has_accept_encoding = false;
        for (name, value) in &headers {
            // Hop-by-hop and framing headers belong to the tunnel hop, not
            // the origin: forwarding a caller's `content-length` next to
            // hyper's own (from `Full`) is a request-smuggling shape, and
            // `proxy-authorization` must never reach the origin.
            let lower = name.to_ascii_lowercase();
            if matches!(
                lower.as_str(),
                "host"
                    | "content-length"
                    | "transfer-encoding"
                    | "connection"
                    | "keep-alive"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "te"
                    | "trailer"
                    | "upgrade"
            ) || connection_tokens.contains(&lower)
            {
                continue;
            }
            has_user_agent |= lower == "user-agent";
            has_accept_encoding |= lower == "accept-encoding";
            builder = builder.header(name.as_str(), value.as_str());
        }
        // Parity with the reqwest client, which always sends both:
        // no User-Agent draws Cloudflare 403/1010 from some providers,
        // and no Accept-Encoding meant origins that gzip anyway
        // returned bytes the tunnel handed on still-compressed.
        if !has_user_agent {
            builder = builder.header(hyper::header::USER_AGENT, DEFAULT_USER_AGENT);
        }
        if !has_accept_encoding {
            builder = builder.header(hyper::header::ACCEPT_ENCODING, "gzip, br");
        }
        let request = builder
            .body(Full::new(body.unwrap_or_default()))
            .map_err(|e| UpstreamError::Transport(format!("tunnel request build failed: {e}")))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|e| UpstreamError::Transport(format!("tunnel request failed: {e}")))?;
        let status = reqwest::StatusCode::from_u16(response.status().as_u16())
            .unwrap_or(reqwest::StatusCode::BAD_GATEWAY);
        let mut response_headers = reqwest::header::HeaderMap::new();
        for (name, value) in response.headers() {
            if let (Ok(name), Ok(value)) = (
                reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes()),
                reqwest::header::HeaderValue::from_bytes(value.as_bytes()),
            ) {
                response_headers.append(name, value);
            }
        }
        let encoding = response_headers
            .get(reqwest::header::CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let stream: BoxStream<'static, std::io::Result<Bytes>> = Box::pin(
            response
                .into_body()
                .into_data_stream()
                .map(|frame| {
                    frame
                        .map(|bytes| bytes)
                        .map_err(|e| std::io::Error::other(e.to_string()))
                }),
        );
        let decoded = decode_tunnel_body(encoding.as_deref(), stream)?;
        if encoding.is_some() {
            // The body is identity now; the compressed length and
            // coding must not ride along to downstream parsers.
            response_headers.remove(reqwest::header::CONTENT_ENCODING);
            response_headers.remove(reqwest::header::CONTENT_LENGTH);
        }
        Ok(UpstreamResponse {
            status,
            headers: response_headers,
            body: UpstreamBody::Stream(deadline_stream(decoded, body_deadline)),
        })
    };
    // Work timeout, not setup: `work` includes send_request, so the
    // origin may already have processed a non-idempotent create.
    // The message must stay absent from is_connect_phase prefixes,
    // or sibling replay can duplicate that create.
    tokio::time::timeout(timeout, work)
        .await
        .map_err(|_| UpstreamError::Transport("tunnel request timed out".into()))?
}

/// Redirect policy for credentialed upstream dispatch. Requests carry API
/// keys in provider-specific headers (`x-api-key`, `x-goog-api-key`, …) that
/// reqwest does not strip on cross-host redirects the way it strips
/// `Authorization`, so a redirect may only stay on the exact origin it
/// started from — same scheme, host, and port, at most five hops. A
/// cross-origin or downgrading redirect is refused rather than followed
/// with the credential attached.
pub(crate) fn same_origin_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() > 5 {
            return attempt.error("too many upstream redirects");
        }
        let Some(first) = attempt.previous().first() else {
            return attempt.follow();
        };
        let url = attempt.url();
        let same_origin = url.scheme() == first.scheme()
            && url.host_str() == first.host_str()
            && url.port_or_known_default() == first.port_or_known_default()
            && url.username().is_empty()
            && url.password().is_none();
        if same_origin {
            attempt.follow()
        } else {
            attempt.error("upstream redirect to a different origin refused")
        }
    })
}

/// Percent-encode one URL path segment (unreserved + sub-delims that
/// model ids legitimately carry, e.g. `@cf/meta/llama` slashes are NOT
/// kept: a slash would add path segments).
pub(crate) fn encode_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

static DIAL_RECHECK_CACHE: std::sync::Mutex<
    Option<std::collections::HashMap<String, (std::time::Instant, bool)>>,
> = std::sync::Mutex::new(None);

/// Dial-time DNS re-check (A-06b): a public name that resolved public
/// when stored can rebind to a private address later. Before every
/// dial, resolve public names and refuse internal answers. Internal
/// names/literals (allow-internal connections) skip: the operator opted
/// into those explicitly. Verdicts cache 60s per host.
///
/// This runs for pinned/proxied exits too, not just direct ones: a
/// CONNECT/SOCKS/relay exit resolves the target at the proxy, outside
/// the client's public-only DNS resolver, so without this check the
/// save/probe-time resolved validation was the only gate and a name
/// flipping to a private answer after it rode the tunnel into the
/// proxy's network. The local answer is the gate (the same rule the
/// resolver documents for direct dials: a public name pointing at a
/// LAN address is refused; use the LAN IP or an internal hostname).
async fn dial_recheck(url: &str) -> Result<(), UpstreamError> {
    let Ok(parsed) = reqwest::Url::parse(url) else { return Ok(()) };
    let Some(host) = parsed.host_str() else { return Ok(()) };
    if host.parse::<std::net::IpAddr>().is_ok()
        || !crate::server::providers_admin::classify_host(host)
    {
        return Ok(());
    }
    {
        let cache = DIAL_RECHECK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ok)) = cache.as_ref().and_then(|m| m.get(host)) {
            if at.elapsed() < std::time::Duration::from_secs(60) {
                return if *ok {
                    Ok(())
                } else {
                    Err(UpstreamError::Transport(format!(
                        "upstream host {host} resolves to an internal address; refusing to dial"
                    )))
                };
            }
        }
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    let resolved = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await;
    // Resolution failure: let reqwest produce its own error. A resolved
    // internal address is a hard refusal.
    let ok = match resolved {
        Ok(Ok(addrs)) => addrs
            .into_iter()
            .all(|a| crate::server::providers_admin::classify_host(&a.ip().to_string())),
        _ => true,
    };
    {
        let mut cache = DIAL_RECHECK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let map = cache.get_or_insert_with(Default::default);
        if map.len() > 512 {
            map.clear();
        }
        map.insert(host.to_string(), (std::time::Instant::now(), ok));
    }
    if ok {
        Ok(())
    } else {
        Err(UpstreamError::Transport(format!(
            "upstream host {host} resolves to an internal address; refusing to dial"
        )))
    }
}

/// Add operator-supplied extra root CA(s) (`OMNIROUTE_EXTRA_CA_CERT`,
/// a PEM bundle path) to a dispatch client builder. TLS roots are
/// rustls' bundled webpki set, so a provider behind a private CA
/// was simply unreachable; this is the explicit opt-in. Parsed
/// once per process; a bad path/bundle warns and adds nothing (the
/// resulting TLS failure names the real problem).
pub(crate) fn with_extra_ca(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    static CERTS: std::sync::OnceLock<Vec<reqwest::Certificate>> = std::sync::OnceLock::new();
    let certs = CERTS.get_or_init(|| {
        let Some(path) = std::env::var_os("OMNIROUTE_EXTRA_CA_CERT") else {
            return Vec::new();
        };
        match std::fs::read(&path)
            .map_err(|e| e.to_string())
            .and_then(|pem| {
                reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| e.to_string())
            }) {
            Ok(certs) => certs,
            Err(e) => {
                tracing::warn!(
                    path = %std::path::Path::new(&path).display(),
                    error = %e,
                    "OMNIROUTE_EXTRA_CA_CERT unusable; continuing with bundled roots"
                );
                Vec::new()
            }
        }
    });
    let mut builder = builder;
    for cert in certs {
        builder = builder.add_root_certificate(cert.clone());
    }
    builder
}

/// A one-off client with explicit egress: reqwest otherwise honours
/// `HTTP_PROXY`/`HTTPS_PROXY`/`ALL_PROXY` from the process environment,
/// silently routing credentialed requests (and the CLI's loopback
/// calls, bearer key attached) through an inherited proxy nobody
/// configured in this gateway. Every client in the tree is built
/// `.no_proxy()` for the same reason; a configured exit is installed
/// explicitly as a `reqwest::Proxy`, never inherited.
pub fn explicit_egress_client() -> Client {
    with_extra_ca(
        Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
            .redirect(same_origin_redirect_policy())
            .user_agent(DEFAULT_USER_AGENT),
    )
    .build()
    .expect("reqwest client")
}

impl UpstreamClient {
    pub fn new(config: &Config) -> Self {
        // reqwest sends no User-Agent unless one is set, and an absent one is
        // not neutral: Cloudflare in front of some providers answers
        // `403 error code: 1010` to it. The opencode lanes overwrite this with
        // their official client string, so this default only decides what the
        // remaining providers identify themselves as.
        Self {
            http: std::sync::RwLock::new(Self::build_client(
                config.connect_timeout_ms,
                config.request_timeout_ms,
            )),
            connect_timeout_ms: std::sync::RwLock::new(config.connect_timeout_ms),
            request_timeout_ms: std::sync::RwLock::new(config.request_timeout_ms),
        }
    }

    fn build_client(connect_timeout_ms: u64, request_timeout_ms: u64) -> Client {
        with_extra_ca(Client::builder()
            .tcp_nodelay(true)
            .no_proxy()
            .dns_resolver(crate::server::providers_admin::public_only_dns_resolver())
            .redirect(same_origin_redirect_policy())
            .user_agent(DEFAULT_USER_AGENT)
            .pool_max_idle_per_host(DIRECT_POOL_MAX_IDLE_PER_HOST)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .connect_timeout(Duration::from_millis(connect_timeout_ms))
            .timeout(Duration::from_millis(request_timeout_ms)))
        .build()
        .expect("reqwest client")
    }

    /// Adopt edited provider-default timeouts without a restart. The
    /// direct client bakes both values in, so it is rebuilt; in-flight
    /// requests keep the client they started with.
    pub fn set_timeouts(&self, connect_timeout_ms: u64, request_timeout_ms: u64) {
        let unchanged = self
            .connect_timeout_ms
            .read()
            .map(|v| *v == connect_timeout_ms)
            .unwrap_or(false)
            && self
                .request_timeout_ms
                .read()
                .map(|v| *v == request_timeout_ms)
                .unwrap_or(false);
        if unchanged {
            return;
        }
        if let Ok(mut v) = self.connect_timeout_ms.write() {
            *v = connect_timeout_ms;
        }
        if let Ok(mut v) = self.request_timeout_ms.write() {
            *v = request_timeout_ms;
        }
        if let Ok(mut http) = self.http.write() {
            *http = Self::build_client(connect_timeout_ms, request_timeout_ms);
        }
    }

    /// The shared direct-egress client, for probe/quota fetches that
    /// resolved to `Exit::Direct`: building a fresh `Client` per
    /// probe discarded connection pooling and re-read the system
    /// proxy environment each time.
    pub fn direct_client(&self) -> Client {
        self.http()
    }

    fn http(&self) -> Client {
        self.http
            .read()
            .map(|c| c.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    fn connect_timeout_ms(&self) -> u64 {
        self.connect_timeout_ms
            .read()
            .map(|v| *v)
            .unwrap_or_else(|e| *e.into_inner())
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
        dial_recheck(url).await?;
        let mut req = self.http().request(method, url);
        for (k, v) in strip_hop_by_hop(headers) {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        // timeout_ms == 0: no reqwest total timeout (it spans connect
        // through body-read, so it is a stream-lifetime cap, not a
        // time-to-headers cap). Callers racing headers + governing
        // body idle themselves pass 0.
        let req = if timeout_ms > 0 {
            req.timeout(Duration::from_millis(timeout_ms))
        } else {
            req
        };
        let response = req.send().await?;
        Ok(UpstreamResponse::from_reqwest(response))
    }

    /// Dispatch through a resolved [`Exit`].
    ///
    /// Three differences from [`execute`] and nothing else, so a proxied request
    /// is byte-identical to a direct one except for the tunnel:
    ///
    /// 1. the client is the pool's cached per-entry `Client` (a proxy cannot be
    ///    set per request in reqwest);
    /// 2. on the CfWorker path the URL is the worker relay and the real origin
    ///    is added as `CF_WORKER_TARGET_HEADER`;
    /// 3. nothing else — headers, body, timeout and the host header all pass
    ///    through untouched.
    ///
    /// Fail-closed lives one level up: an unresolved *required* or pool egress
    /// never reaches this method, so a missing exit is a `503 EGRESS_ERROR_CODE`
    /// at the dispatch site rather than a direct dial here.
    pub async fn execute_via(
        &self,
        exit: Exit,
        target_url: &str,
        method: Method,
        headers: Vec<(String, String)>,
        body: Option<Bytes>,
        timeout_ms: u64,
    ) -> Result<UpstreamResponse, UpstreamError> {
        // Every exit, not just direct: a pinned tunnel/relay resolves
        // the target at the proxy, where the client's public-only DNS
        // resolver never sees the answer (see `dial_recheck`).
        dial_recheck(target_url).await?;
        let (client, url, tunnel_url) = match exit {
            Exit::Direct => (self.http(), target_url.to_string(), None),
            Exit::Pinned {
                client,
                url_override,
                tunnel_url,
                ..
            } => (
                client.clone(),
                url_override.unwrap_or_else(|| target_url.to_string()),
                tunnel_url,
            ),
        };
        if let Some(proxy_url) = tunnel_url.as_deref() {
            // Scheme is case-insensitive: `HTTP://…` must take the tunnel
            // too, not reqwest's absolute-form forward-proxy path.
            if url
                .get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("http://"))
            {
                return connect_tunnel_send(
                    proxy_url,
                    &url,
                    method,
                    headers,
                    body,
                    timeout_ms,
                    self.connect_timeout_ms(),
                )
                .await;
            }
        }
        self.send(client, &url, method, headers, body, timeout_ms)
            .await
    }

    /// Shared request builder for both exits.
    async fn send(
        &self,
        client: Client,
        url: &str,
        method: Method,
        headers: Vec<(String, String)>,
        body: Option<Bytes>,
        timeout_ms: u64,
    ) -> Result<UpstreamResponse, UpstreamError> {
        let mut req = client.request(method, url);
        for (k, v) in strip_hop_by_hop(headers) {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.body(b);
        }
        // timeout_ms == 0: no reqwest total timeout (it spans connect
        // through body-read, so it is a stream-lifetime cap, not a
        // time-to-headers cap). Callers racing headers + governing
        // body idle themselves pass 0.
        let req = if timeout_ms > 0 {
            req.timeout(Duration::from_millis(timeout_ms))
        } else {
            req
        };
        let response = req.send().await?;
        Ok(UpstreamResponse::from_reqwest(response))
    }
}

/// The one API-root derivation chat, aux (embeddings/rerank/…) and
/// models-listing URLs all share. Three private derivations disagreed
/// for 15 registry bases: bare hosts got `/v1/chat/completions` +
/// `/v1/models` but bare `/embeddings`, and a tenant segment after
/// `/v1/` (gitlawb `.../v1/xiaomi-mimo`) was kept by chat, dropped by
/// models, and kept differently by aux. Rules: strip a trailing
/// chat/messages/responses/models path; a bare host gains `/v1`; an
/// already-versioned or pathed base is its own root (tenant segments
/// preserved, never truncated at the first `/v1/`).
pub fn api_root(base: &str) -> String {
    let mut b = base.trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/messages", "/responses", "/completions", "/models"] {
        if let Some(stripped) = b.strip_suffix(suffix) {
            b = stripped.trim_end_matches('/').to_string();
            break;
        }
    }
    let after_scheme = b.split("://").nth(1).unwrap_or(&b);
    if !after_scheme.contains('/') {
        format!("{b}/v1")
    } else {
        b
    }
}

/// Parity: `normalizeOpenAIChatUrl`
/// (`open-sse/executors/default/urlNormalizers.ts`), on the shared
/// [`api_root`]: a base that already carries a chat path is used as-is;
/// a versioned root gains `/chat/completions`; an unversioned pathed
/// base keeps the historical `/v1/chat/completions` insertion.
fn normalize_openai_chat_url(base: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.ends_with("/chat/completions") || b.ends_with("/responses") || b.ends_with("/chat") {
        b.to_string()
    } else if b.ends_with("/v1") || b.contains("/v1/") || !b.split("://").nth(1).unwrap_or(b).contains('/') {
        format!("{}/chat/completions", api_root(b))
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

/// Header names that carry a credential. `extra_headers` may not set
/// them: the resolved key (or its deliberate absence) owns auth, so a
/// static `Authorization: Bearer` extra can never duplicate or shadow it.
pub(crate) fn is_auth_header_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "x-api-key" | "x-goog-api-key" | "key"
    )
}

/// Emit the one credential header for `entry`, if any. `AuthHeader::None`
/// (local/anonymous lanes) emits nothing even when a key was resolved —
/// sending it anyway leaked a paid key onto a no-auth endpoint. A blank
/// or placeholder key is no key: never `Bearer ` with an empty token.
pub(crate) fn push_auth_header(
    headers: &mut Vec<(String, String)>,
    auth_header: AuthHeader,
    key: Option<&str>,
) {
    let Some(key) = key.filter(|k| crate::config::is_usable_api_key(k)) else {
        return;
    };
    let key = key.trim();
    match auth_header {
        AuthHeader::None => {}
        AuthHeader::Bearer => headers.push(("authorization".into(), format!("Bearer {key}"))),
        AuthHeader::XApiKey => headers.push(("x-api-key".into(), key.to_string())),
        AuthHeader::Key => headers.push(("Key".into(), key.to_string())),
        AuthHeader::XGoogApiKey => headers.push(("x-goog-api-key".into(), key.to_string())),
    }
}

/// Append registry extra headers, dropping any credential header (see
/// [`is_auth_header_name`]) and exact-name duplicates of headers already
/// present, so auth can never appear twice on the wire.
fn push_extra_headers(headers: &mut Vec<(String, String)>, entry: &RegistryEntry) {
    for (k, v) in &entry.extra_headers {
        if is_auth_header_name(k)
            || headers.iter().any(|(name, _)| name.eq_ignore_ascii_case(k))
        {
            continue;
        }
        headers.push((k.clone(), v.clone()));
    }
}

/// Session header Command Code's Provider API requires from 2026-12-23
/// 00:00 UTC: GOAT/Pro/Max requests to `/provider/v1/chat/completions`,
/// `/responses` and `/messages` without one fail `400
/// session_id_required`. One stable value per conversation, 1-256
/// printable ASCII characters (a UUID works).
pub const COMMAND_CODE_SESSION_HEADER: &str = "CommandCode-Session-Id";

/// True when this attempt talks to Command Code: the registered
/// `command-code` provider, or any compatible-family node whose base
/// points at the Command Code API host.
pub fn is_command_code_target(provider: &str, base_or_url: &str) -> bool {
    provider == "command-code"
        || reqwest::Url::parse(base_or_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .is_some_and(|host| host.eq_ignore_ascii_case("api.commandcode.ai"))
}

/// Point the Command Code session header at `session`, replacing any
/// value already present so exactly one goes on the wire.
pub fn set_command_code_session_header(headers: &mut Vec<(String, String)>, session: &str) {
    match headers
        .iter_mut()
        .find(|(key, _)| key.eq_ignore_ascii_case(COMMAND_CODE_SESSION_HEADER))
    {
        Some(slot) => slot.1 = session.to_string(),
        None => headers.push((COMMAND_CODE_SESSION_HEADER.to_string(), session.to_string())),
    }
}

/// Guarantee a session header on Command Code attempts built here
/// (probes, model sync, onboarding: single-shot calls with no
/// conversation, so a fresh UUID each). The chat path overwrites it
/// with a conversation-stable value. A static value from registry
/// extra headers is left alone; per-connection custom headers still
/// win later in `exit_for_egress`.
fn ensure_command_code_session_header(
    provider: &str,
    base: &str,
    headers: &mut Vec<(String, String)>,
) {
    if !is_command_code_target(provider, base)
        || headers
            .iter()
            .any(|(key, _)| key.eq_ignore_ascii_case(COMMAND_CODE_SESSION_HEADER))
    {
        return;
    }
    headers.push((
        COMMAND_CODE_SESSION_HEADER.to_string(),
        uuid::Uuid::new_v4().to_string(),
    ));
}

/// Resolve the upstream URL + auth headers for (provider, model, stream).
///
/// `key_override` is the attempt's already-resolved credential (see the
/// no-fallback note at its use); `None` sends no credential header.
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
    // A compatible-family attempt must carry its own connection's base:
    // the registry entry's base is whichever sibling connection registered
    // last, and sending this account's key there crosses accounts. Static
    // providers keep the config/registry default base.
    let resolved_base = base_override
        .filter(|b| !b.trim().is_empty())
        .or_else(|| {
            if entry.is_compatible {
                None
            } else {
                cfg.base_url_for(reg, provider)
            }
        });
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
                format!(
                    "no upstream configured for provider '{provider}': set the connection's base URL (for example {})",
                    crate::registry::example_base_url(provider)
                ),
            ))
        }
    };
    let cf_base;
    let base = if crate::registry::is_cloudflare_ai(provider) {
        match crate::registry::cloudflare_ai_base(Some(base), None) {
            Some(b) => { cf_base = b; cf_base.as_str() }
            None => return Err(ApiError::new(500, format!(
                "provider '{provider}' needs an account id: set the connection account id or a base URL containing /accounts/<id>/"))),
        }
    } else {
        base.trim_end_matches('/')
    };

    // Placeholder bases are templates, not endpoints: never dial
    // literal braces (`{account}`, `{region}`) on any lane. Guards at
    // write/config time miss stored/imported rows and overrides, so
    // the executor — the last common funnel — refuses.
    if base.contains('{') || base.contains('}') {
        return Err(ApiError::new(
            500,
            format!(
                "provider '{provider}' base URL still contains a placeholder ({base}); set the connection's real base URL (for example https://<your-account>.snowflakecomputing.com/api/v2 or your Databricks workspace URL)"
            ),
        ));
    }
    // Search providers have no chat endpoint: building one invents
    // `https://api.tavily.com/v1/chat/completions` (and brave without
    // its subscription-token header). Refuse locally, naming the
    // surface that does exist. Header-only callers (models listing,
    // quota) already skip search providers before reaching here.
    if crate::search::SearchKind::for_provider(provider).is_some() {
        return Err(ApiError::new(
            400,
            format!(
                "provider '{provider}' is a search provider with no chat endpoint; use /v1/search"
            ),
        ));
    }

    // The caller resolved this attempt's credential: a managed account's
    // own key, the free lane's `public`/keyed choice, or — only when no
    // account exists — the provider config key. `None`/blank here means
    // this account deliberately has no key; falling back to the provider
    // config/overlay key would spend another account's paid credential
    // on a free/anonymous attempt, so there is no fallback.
    let key = key_override.filter(|k| crate::config::is_usable_api_key(k));

    let mut headers: Vec<(String, String)> = Vec::new();
    let (url, mut headers) = match entry.format {
        Format::Claude => {
            headers.push(("content-type".into(), "application/json".into()));
            headers.push(("accept".into(), "application/json".into()));
            push_auth_header(&mut headers, entry.auth_header, key.as_deref());
            push_extra_headers(&mut headers, entry);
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
            (url, headers)
        }
        Format::Gemini => {
            headers.push(("content-type".into(), "application/json".into()));
            push_auth_header(&mut headers, entry.auth_header, key.as_deref());
            push_extra_headers(&mut headers, entry);
            let action = if stream {
                "streamGenerateContent?alt=sse"
            } else {
                "generateContent"
            };
            // The model id is one path segment: encode it so a crafted
            // id ("../../v1beta/files", "?key=evil#x") cannot traverse
            // or inject query/fragment into a URL carrying the key.
            let url = format!("{base}/models/{}:{action}", encode_path_segment(model));
            (url, headers)
        }
        Format::OpenAI | Format::OpenAIResponses => {
            headers.push(("content-type".into(), "application/json".into()));
            push_auth_header(&mut headers, entry.auth_header, key.as_deref());
            push_extra_headers(&mut headers, entry);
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
            let url = if entry.format == Format::OpenAIResponses {
                match entry.chat_path.clone() {
                    Some(p) => format!("{base}{p}"),
                    None if base.ends_with("/responses") => base.to_string(),
                    None => format!("{base}/responses"),
                }
            } else {
                match entry.chat_path.clone() {
                    Some(p) => format!("{base}{p}"),
                    None => normalize_openai_chat_url(&base),
                }
            };
            (url, headers)
        }
    };
    ensure_command_code_session_header(provider, base, &mut headers);
    Ok((url, headers))
}

/// Extract status/body/error info from an upstream response into an ApiError.
pub fn upstream_error(status: u16, body: Option<Value>) -> ApiError {
    upstream_error_with_text(status, body, None)
}

/// Preserve a bounded plain-text upstream diagnostic when the provider does
/// not return the usual JSON error envelope. This keeps clients from seeing
/// only the unhelpful `upstream error <status>` fallback.
pub fn upstream_error_with_text(
    status: u16,
    body: Option<Value>,
    raw_text: Option<&str>,
) -> ApiError {
    let message = body
        .as_ref()
        .and_then(|b| {
            b.pointer("/error/message")
                .and_then(|m| m.as_str())
                .or_else(|| b.pointer("/error").and_then(|m| m.as_str()))
                .or_else(|| b.get("message").and_then(|m| m.as_str()))
                .map(str::to_string)
        })
        .or_else(|| {
            raw_text
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("upstream error {status}"));
    // Bound every path, not just plain text: a JSON `error.message` was
    // forwarded unbounded, so a broken/hostile upstream could hand clients
    // an arbitrarily large (or internal-detail-laden) error body.
    let message: String = scrub_credentials(&message).trim().chars().take(500).collect();
    let mut error = ApiError::new(status, message);
    // Preserve the upstream's own structured verdict instead of re-deriving
    // type/code from the status alone: `insufficient_quota` on a 429,
    // Anthropic `overloaded_error`, Gemini `RESOURCE_EXHAUSTED` and friends
    // are what clients (and this gateway's terminal-quota classification,
    // which reads `code`/`etype`) branch on. Dropping them made every
    // upstream failure look like the generic status mapping. Only
    // token-shaped values are trusted — a code/type is an identifier, never
    // free text.
    if let Some(b) = body.as_ref() {
        // String code first, then Gemini's canonical status. A numeric
        // code merely repeats the HTTP status and would displace the
        // generic mapping clients branch on (`rate_limit_exceeded`), so
        // it is dropped.
        let code = b
            .pointer("/error/code")
            .and_then(|c| c.as_str())
            .map(str::to_string)
            .or_else(|| b.pointer("/error/status").and_then(|c| c.as_str()).map(str::to_string))
            .filter(|c| !c.chars().all(|ch| ch.is_ascii_digit()));
        if let Some(code) = code.filter(|c| is_error_token(c)) {
            error.code = code;
        }
        // The type, unlike the code, is only preserved when it is standard
        // OpenAI/Anthropic vocabulary: a provider-private type
        // (`FreeUsageLimitError`, ...) must not replace the gateway
        // taxonomy clients branch on (`rate_limit_error` for a 429).
        if let Some(etype) = b
            .pointer("/error/type")
            .and_then(|t| t.as_str())
            .filter(|t| is_standard_error_type(t))
        {
            error.etype = etype.to_string();
        }
        // Param / request id / details: clients branch on param, support
        // correlates on request id, and details carry the field-level
        // verdict. All bounded and secret-scrubbed; a wrapper shape
        // ({error:{error:{...}}}) is unwrapped one level.
        let inner = b
            .pointer("/error/error")
            .filter(|v| v.is_object())
            .unwrap_or_else(|| b.get("error").unwrap_or(b));
        if let Some(param) = inner
            .get("param")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty() && v.len() <= 128)
        {
            error.param = Some(param.to_string());
        }
        error.upstream_request_id = [
            "/error/request_id",
            "/error/requestId",
            "/request_id",
            "/requestId",
            "/error/id",
        ]
        .iter()
        .find_map(|ptr| b.pointer(ptr).and_then(|v| v.as_str()))
        .filter(|v| !v.is_empty() && v.len() <= 128 && !v.chars().any(char::is_whitespace))
        .map(str::to_string);
        if let Some(details) = inner.get("details").or_else(|| inner.get("errors")) {
            let scrubbed = scrub_error_details(details, 0);
            if scrubbed.to_string().len() <= 2048 {
                error.details = Some(scrubbed);
            }
        }
    }
    error
}

/// Scrub credential-shaped tokens from upstream error text before it is
/// returned to clients or logged: providers (and middleboxes) echo the
/// presented key in 401 bodies, and the gateway must not amplify that.
pub fn scrub_credentials(text: &str) -> String {
    // Embedded credential assignments first, judged by the one
    // shared predicate and grammar (`cookie=…`, `"auth": "…"`,
    // `master_key\t=\t…`): the token scan below only knew a few
    // `name=` prefixes and leaked the rest of the family verbatim
    // in client-facing error text.
    let mut assigned = String::with_capacity(text.len());
    let mut cursor = 0;
    for found in crate::credential_assignments(text) {
        // No length floor: `pin=123` in an error echo is still the
        // credential, and the grammar already refuses literals.
        assigned.push_str(&text[cursor..found.value_start]);
        assigned.push_str("[redacted]");
        cursor = found.value_end;
    }
    assigned.push_str(&text[cursor..]);
    // Scheme words: the assignment grammar refuses `Bearer`/`Basic`
    // as a value, and the token scan below only catches >=40-char
    // digit-bearing tokens, so the credential behind the scheme
    // word leaked. A scheme is credential context on its own —
    // no length floor and no value-shape requirement (short and
    // lowercase `Basic abcdefgh` are live credential shapes);
    // the only guard is English prose after the scheme word
    // (`basic understanding`, `Bearer required`), the same
    // follower stoplist the redaction family uses. The scheme
    // is read from normalized segments, not exact previous-token
    // equality: `Authorization:Bearer`, `"authorization":"basic"`,
    // `Bearer:` and quoted schemes all arm the next token, a
    // separator token (`Bearer - …`) does not disarm it, and a
    // value attached in the same token (`Basic:abcdefgh`) is
    // scrubbed with it.
    fn prose_follower(segment: &str) -> bool {
        matches!(
            segment,
            "authentication" | "authorization" | "authentification"
                | "understanding" | "required" | "expired" | "invalid"
                | "missing" | "rotation" | "rotated" | "refresh" | "count"
                | "counts" | "limit" | "window" | "length" | "value"
                | "values" | "based" | "scheme" | "header" | "headers"
                | "field" | "type" | "format" | "method" | "enabled"
                | "disabled" | "support" | "supported" | "usage"
                | "management" | "generation" | "validation"
                | "verification" | "exchange" | "endpoint" | "provider"
                | "service" | "auth" | "signature" | "signing"
                | "hash" | "flow" | "login" | "callback" | "grant"
                | "scope" | "client" | "server" | "integration" | "setup"
                | "configuration" | "settings" | "documentation"
                | "example" | "examples" | "address" | "mismatch"
                | "failure" | "error" | "check" | "algorithm" | "process"
                | "protocol" | "oauth" | "oauth2" | "bearer" | "basic"
                // An already-redacted placeholder (`Bearer:
                // [redacted] <canary>`, where the assignment pass
                // ate the prose word) must not disarm the scheme.
                | "redacted"
        )
    }
    // A prose follower (`Bearer authentication …`) does not
    // disarm the scheme: the credential can ride behind the
    // prose word, so one more token stays in scheme context
    // and is scrubbed unless it is itself plain English
    // (`basic authentication is enabled`).
    fn common_word(segment: &str) -> bool {
        prose_follower(segment)
            || matches!(
                segment,
                "is" | "was" | "are" | "be" | "been" | "for" | "the"
                    | "this" | "that" | "with" | "from" | "and" | "or"
                    | "to" | "of" | "in" | "on" | "at" | "by" | "not"
                    | "no" | "failed" | "fails" | "a" | "an"
            )
    }
    let mut pending_scheme = false;
    let mut pending_after_prose = false;
    let mut out_tokens: Vec<String> = Vec::new();
    for token in assigned.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| {
            matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>'
            )
        });
        let lower = trimmed.to_ascii_lowercase();
        let segments: Vec<&str> = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|segment| !segment.is_empty())
            .collect();
        if (pending_scheme || pending_after_prose) && segments.is_empty() {
            out_tokens.push(token.to_string());
            continue;
        }
        if pending_after_prose && !segments.is_empty() {
            pending_after_prose = false;
            if segments.iter().any(|segment| !common_word(segment)) {
                pending_scheme = false;
                out_tokens.push("[redacted]".to_string());
                continue;
            }
        }
        if pending_scheme && segments.iter().any(|segment| !prose_follower(segment)) {
            pending_scheme = false;
            out_tokens.push("[redacted]".to_string());
            continue;
        }
        if pending_scheme && !segments.is_empty() {
            // All-prose follower: keep the scheme armed for one
            // more token instead of disarming on the prose word.
            pending_scheme = false;
            pending_after_prose = true;
            out_tokens.push(token.to_string());
            continue;
        }
        let scheme_at = segments
            .iter()
            .position(|segment| matches!(*segment, "bearer" | "basic"));
        if let Some(at) = scheme_at {
            if segments[at + 1..]
                .iter()
                .any(|segment| !prose_follower(segment))
            {
                pending_scheme = false;
                out_tokens.push("[redacted]".to_string());
                continue;
            }
            if at + 1 < segments.len() {
                // Scheme with an attached prose follower
                // (`Bearer:authentication …`): same one-more-token
                // arming as the spaced spelling.
                pending_after_prose = true;
            }
        }
        pending_scheme = matches!(segments.last(), Some(&"bearer" | &"basic"));
        let known_prefix = [
            "sk-", "sk_", "gsk_", "xai-", "aiza", "ghp_", "github_pat_",
            "bearer", "api_key=", "apikey=", "key=", "token=", "secret=",
        ]
        .iter()
        .any(|p| lower.starts_with(p) || lower.contains(&format!("={}", p.trim_end_matches('='))));
        let long_token = trimmed.len() >= 40
            && trimmed.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && trimmed.chars().any(|c| c.is_ascii_digit())
            && trimmed.chars().any(|c| c.is_ascii_alphabetic());
        out_tokens.push(if known_prefix || long_token {
            "[redacted]".to_string()
        } else {
            token.to_string()
        });
    }
    out_tokens.join(" ")
}

/// Recursively scrub structured error detail: secret-shaped keys drop,
/// strings bound, depth/size cap. Detail is diagnostic, never a channel
/// for credentials an upstream echoed back.
fn scrub_error_details(value: &Value, depth: usize) -> Value {
    if depth > 4 {
        return Value::Null;
    }
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                // The one shared credential-name family: the private
                // substring list this replaces leaked `auth`,
                // `cookie`, `session`, `signature`, `webhook`,
                // `connection_string` and `private` detail fields,
                // and dropped non-secret `monkey`/`public_key`.
                .filter(|(k, _)| !crate::credential_shaped_name(k))
                .take(32)
                .map(|(k, v)| (k.clone(), scrub_error_details(v, depth + 1)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .take(32)
                .map(|v| scrub_error_details(v, depth + 1))
                .collect(),
        ),
        Value::String(text) => Value::String(scrub_credentials(text).chars().take(300).collect()),
        other => other.clone(),
    }
}

/// Standard OpenAI/Anthropic error types worth preserving verbatim.
fn is_standard_error_type(value: &str) -> bool {
    matches!(
        value,
        "invalid_request_error"
            | "authentication_error"
            | "permission_error"
            | "not_found_error"
            | "rate_limit_error"
            | "api_error"
            | "overloaded_error"
            | "billing_error"
            | "request_too_large"
            | "server_error"
            | "insufficient_quota"
            | "payment_required"
    )
}

/// A structured error code/type worth forwarding: short identifier chars only.
fn is_error_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

#[cfg(test)]
mod egress_dispatch_tests {
    use super::*;
    use crate::upstream::egress::{ProxyPool, CF_WORKER_TARGET_HEADER};

    fn test_config() -> Config {
        // The loader fills every field with real defaults; the client builder
        // only reads the two timeouts, so a tempdir + load is the cheapest
        // honest construction (the same shape the sibling `cfg()` uses).
        let dir = tempfile::tempdir().unwrap();
        // Explicit dir + pinned-empty process env: mutating
        // OMNIROUTE_DATA_DIR raced parallel config tests in this binary.
        let mut c =
            Config::load_with_process_env(dir.path().to_path_buf(), None, &|_| None).unwrap();
        let _ = &mut c;
        c
    }

    /// Credentialed dispatch follows a same-origin redirect but refuses a
    /// cross-origin one, so provider auth headers never ride to a second
    /// host.
    #[tokio::test]
    async fn redirects_stay_on_the_starting_origin() {
        use std::io::{Read, Write};
        fn spawn(handler: impl Fn(&str, u16) -> String + Send + 'static) -> u16 {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            std::thread::spawn(move || {
                for stream in listener.incoming().take(4) {
                    let Ok(mut stream) = stream else { continue };
                    let mut buffer = [0u8; 4096];
                    let read = stream.read(&mut buffer).unwrap_or(0);
                    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    let _ = stream.write_all(handler(&request, port).as_bytes());
                }
            });
            port
        }
        let other = spawn(|_, _| {
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
        });
        let origin = spawn(move |request, port| {
            if request.contains("/same") {
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{port}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else if request.contains("/cross") {
                format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{other}/landed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string()
            }
        });
        let client = UpstreamClient::new(&test_config());
        let landed = client
            .execute(
                &format!("http://127.0.0.1:{origin}/same"),
                Method::GET,
                vec![("x-api-key".into(), "test-key".into())],
                None,
                5_000,
            )
            .await
            .unwrap();
        assert_eq!(landed.status, 200, "same-origin redirect is followed");
        let refused = client
            .execute(
                &format!("http://127.0.0.1:{origin}/cross"),
                Method::GET,
                vec![("x-api-key".into(), "test-key".into())],
                None,
                5_000,
            )
            .await;
        assert!(refused.is_err(), "cross-origin redirect must be refused");
    }

    /// The manual CONNECT tunnel speaks the same dialect as the
    /// reqwest client: default User-Agent + Accept-Encoding when the
    /// caller set neither, hop-by-hop (incl. Connection-token)
    /// headers stripped, and a gzip response stream-decoded with the
    /// stale content-encoding/length removed.
    #[tokio::test]
    async fn connect_tunnel_injects_headers_and_decodes_gzip() {
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        let captured = Arc::new(Mutex::new(String::new()));
        let sink = captured.clone();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // CONNECT head.
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while !buf.ends_with(b"\r\n\r\n") {
                if stream.read(&mut byte).unwrap_or(0) == 0 {
                    return;
                }
                buf.push(byte[0]);
            }
            let _ = stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
            // Tunneled request head + body (content-length framed).
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let read = stream.read(&mut chunk).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request).into_owned();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length: usize = text[..head_end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .and_then(|v| v.trim().parse().ok())
                        })
                        .unwrap_or(0);
                    if request.len() >= head_end + 4 + length {
                        break;
                    }
                }
            }
            *sink.lock().unwrap() = String::from_utf8_lossy(&request).into_owned();
            let payload = br#"{"ok":true}"#;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
            let _ = encoder.write_all(payload);
            let gzipped = encoder.finish().unwrap();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                gzipped.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&gzipped);
        });
        let client = UpstreamClient::new(&test_config());
        let response = client
            .execute_via(
                Exit::Pinned {
                    client: client.http(),
                    url_override: None,
                    egress_key: "http://127.0.0.1".into(),
                    tunnel_url: Some(format!("http://127.0.0.1:{port}")),
                },
                "http://upstream.example/v1/chat",
                Method::POST,
                vec![
                    ("content-type".into(), "application/json".into()),
                    ("connection".into(), "x-hop-secret".into()),
                    ("x-hop-secret".into(), "must-not-cross".into()),
                    ("x-api-key".into(), "test-key".into()),
                ],
                Some(Bytes::from_static(b"{}")),
                5_000,
            )
            .await
            .unwrap();
        assert_eq!(response.status, 200);
        assert!(
            response.headers.get("content-encoding").is_none(),
            "decoded body must not keep the gzip label"
        );
        let text = response.text_capped(1024).await.unwrap();
        assert_eq!(text, "{\"ok\":true}", "gzip body decoded, not identity-labelled");
        let request = captured.lock().unwrap().to_ascii_lowercase();
        assert!(
            request.contains(&format!("user-agent: {}", DEFAULT_USER_AGENT.to_ascii_lowercase())),
            "default UA injected: {request}"
        );
        assert!(request.contains("accept-encoding: gzip, br"), "{request}");
        assert!(!request.contains("must-not-cross"), "Connection-token header stripped: {request}");
        assert!(request.contains("x-api-key: test-key"), "{request}");
    }

    /// A direct exit dispatches from the ordinary client, unchanged.
    #[tokio::test]
    async fn a_direct_exit_dials_the_target_url() {
        let client = UpstreamClient::new(&test_config());
        let exit = Exit::Direct;
        // A target that is unreachable here: the point of the test is that the
        // *direct* path is preserved (it errors on connect, it does not 503 with
        // an egress code, and no proxy header is added).
        let err = client
            .execute_via(
                exit,
                "http://127.0.0.1:1/v1/chat",
                Method::POST,
                Vec::new(),
                None,
                500,
            )
            .await
            .unwrap_err();
        let rendered = err.to_string();
        assert!(
            !rendered.contains("proxy"),
            "a direct dial reports a plain connect failure: {rendered}"
        );
    }

    /// The worker path adds the target-origin header and hits the worker host.
    #[tokio::test]
    async fn the_worker_path_rewrites_the_url_and_sets_the_target_header() {
        let client = UpstreamClient::new(&test_config());
        let (url, origin) = crate::upstream::egress::rewrite_for_worker(
            "https://relay.example.workers.dev",
            "https://api.anthropic.com/v1/messages?beta=true",
        )
        .unwrap();
        assert_eq!(
            url,
            "https://relay.example.workers.dev/v1/messages?beta=true"
        );
        assert_eq!(origin, "https://api.anthropic.com");

        // Drive the shared send path to observe the headers the worker would
        // receive: we assert the (url, target-header) tuple the caller builds,
        // since a real worker needs network.
        let mut headers = vec![("content-type".into(), "application/json".into())];
        headers.push((CF_WORKER_TARGET_HEADER.into(), origin));
        assert!(headers
            .iter()
            .any(|(k, v)| k == CF_WORKER_TARGET_HEADER && v == "https://api.anthropic.com"));
        // The request still reaches the worker, not the upstream: a connect to
        // the (unreachable here) worker host is the expected failure, and it
        // names the worker host.
        let err = client
            .send(client.http(), &url, Method::POST, headers, None, 500)
            .await
            .unwrap_err();
        let rendered = err.to_string();
        assert!(rendered.contains("relay.example.workers.dev"), "{rendered}");
    }

    /// A pinned exit dispatches through the pool's cached per-entry client and
    /// never a rebuilt one. reqwest has no per-request proxy, so the only way a
    /// proxied request can work is through the client that carries the proxy —
    /// the cache must hand back that same handle every call.
    #[tokio::test]
    async fn a_pinned_exit_uses_the_cached_entry_client() {
        let mut pool = ProxyPool::new(5_000, 30_000);
        let pin_id = pool
            .adopt_required_url("conn-1", "http://user:pw@127.0.0.1:1")
            .expect("adoptable pin");
        assert!(pin_id.starts_with("required:conn-1:"));
        let resolved = pool
            .resolve(Some(&pin_id))
            .unwrap()
            .expect("the adopted pin");
        assert!(
            !resolved.rewrite_to_worker,
            "an HTTP entry tunnels, it does not rewrite"
        );
        assert_eq!(resolved.throttle_key(), "http://127.0.0.1:1");

        let client = UpstreamClient::new(&test_config());
        let first = pool.client_for(&pin_id).unwrap();
        let second = pool.client_for(&pin_id).unwrap();
        assert_eq!(
            pool.client_count(),
            1,
            "one client per entry: built lazily, never per call"
        );
        let _ = (first, second);

        // Dispatch through it: the request goes to the target via the tunnel,
        // so it fails on the tunnel (127.0.0.1:1), not on DNS.
        let pinned = pool.client_for(&pin_id).unwrap();
        let err = client
            .execute_via(
                Exit::Pinned {
                    client: pinned,
                    url_override: None,
                    egress_key: resolved.throttle_key(),
                    tunnel_url: Some("http://user:pw@127.0.0.1:1".into()),
                },
                "http://example.invalid/v1",
                Method::POST,
                Vec::new(),
                None,
                500,
            )
            .await
            .unwrap_err();
        // The assertion is on the *kind*, not on reqwest's error text: reqwest
        // does not echo the proxy address in a transport failure, so matching on
        // the message would be flaky. What matters is that it failed as a
        // transport/connect error against the tunnel target — i.e. the request
        // went to the dead proxy and died there, not that it resolved DNS for the
        // real origin and dialled it directly.
        assert!(
            matches!(
                err,
                crate::upstream::executor::UpstreamError::Reqwest(_)
                    | crate::upstream::executor::UpstreamError::Io(_)
                    | crate::upstream::executor::UpstreamError::Transport(_)
            ),
            "a pinned exit through a dead proxy must fail as a transport error, not resolve direct"
        );
    }

    /// An `https://` proxy expects TLS before CONNECT; the manual tunnel
    /// must refuse rather than send Basic proxy credentials in cleartext,
    /// and nothing may reach the proxy socket.
    #[tokio::test]
    async fn an_https_proxy_is_never_tunnelled_in_cleartext() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let client = UpstreamClient::new(&test_config());
        let err = client
            .execute_via(
                Exit::Pinned {
                    client: client.http(),
                    url_override: None,
                    egress_key: "https://127.0.0.1".into(),
                    tunnel_url: Some(format!("https://user:pw@127.0.0.1:{port}")),
                },
                "http://example.invalid/v1",
                Method::POST,
                Vec::new(),
                None,
                500,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("https"), "{err}");
        assert!(
            listener.accept().is_err(),
            "no cleartext CONNECT may reach an https proxy"
        );
    }

    /// A pinned exit must not skip the dial-time DNS re-check: the
    /// tunnel resolves the target at the proxy, outside the client's
    /// public-only resolver, so a public name that has rebound to a
    /// private answer is refused before anything reaches the proxy.
    /// (Direct dials always re-checked; test/sync/chat through a
    /// proxy relied on stale save/probe-time validation alone.)
    #[tokio::test]
    async fn a_pinned_exit_refuses_a_rebound_public_name_before_the_proxy() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        // Seed the verdict a rebind produces, so the test needs no DNS.
        {
            let mut cache = DIAL_RECHECK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            cache.get_or_insert_with(Default::default).insert(
                "rebind-pinned.example".to_string(),
                (std::time::Instant::now(), false),
            );
        }
        let client = UpstreamClient::new(&test_config());
        let err = client
            .execute_via(
                Exit::Pinned {
                    client: client.http(),
                    url_override: None,
                    egress_key: "http://127.0.0.1".into(),
                    tunnel_url: Some(format!("http://127.0.0.1:{port}")),
                },
                "http://rebind-pinned.example/v1/models",
                Method::GET,
                Vec::new(),
                None,
                500,
            )
            .await
            .unwrap_err();
        {
            let mut cache = DIAL_RECHECK_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(map) = cache.as_mut() {
                map.remove("rebind-pinned.example");
            }
        }
        assert!(
            err.to_string().contains("resolves to an internal address"),
            "{err}"
        );
        assert!(
            listener.accept().is_err(),
            "nothing may reach the proxy for a rebound target"
        );
    }

    /// Fail-closed: an unavailable required proxy produces the 503 ApiError the
    /// dispatch site maps to `EGRESS_ERROR_CODE`, never a direct dial.
    #[test]
    fn proxy_credentials_percent_decode_never_panics_on_multibyte() {
        assert_eq!(
            crate::percent_decode_bytes("%a\u{e9}", false),
            "%a\u{e9}".as_bytes()
        );
        assert_eq!(crate::percent_decode_bytes("a%40b", false), b"a@b");
    }

    #[test]
    fn an_unavailable_required_proxy_maps_to_the_egress_error() {
        let pool = ProxyPool::new(5_000, 30_000);
        let err = pool.resolve(Some("gone")).unwrap_err();
        let api = crate::errors::ApiError::new(503, err.message());
        assert_eq!(api.status, 503);
        assert_eq!(
            crate::upstream::egress::EGRESS_ERROR_CODE,
            "free_lane_egress"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::static_registry;
    use serde_json::json;

    #[test]
    fn block9_connect_phase_spellings_matrix() {
        // Every transport spelling minted before the upstream
        // could see the request is connect-phase; spellings
        // minted after dispatch (tunnel request sent, body
        // decode) are dispatched verdicts and must not fold as
        // local over a proven quota sibling.
        for msg in [
            "proxy connect failed: refused",
            "proxy CONNECT refused with HTTP 403",
            "proxy CONNECT timed out",
            "proxy closed during CONNECT",
            "proxy CONNECT response too large",
            "tunnel handshake failed: eof",
            "tunnel request build failed: bad header",
            "invalid proxy URL: parse error",
            "invalid target URL: parse error",
            "proxy scheme 'https' cannot tunnel an http target here",
            "proxy URL has no host",
            "proxy URL has no port",
            "target URL has no host",
            "upstream host x.test resolves to an internal address; refusing to dial",
        ] {
            assert!(
                UpstreamError::Transport(msg.to_string()).is_connect_phase(),
                "{msg}"
            );
        }
        for msg in [
            "tunnel request failed: connection reset",
            "tunnel request timed out",
            "upstream body is not valid UTF-8",
            "upstream sent unsupported content-encoding 'zstd' through CONNECT tunnel",
            "upstream headers timed out",
        ] {
            assert!(
                !UpstreamError::Transport(msg.to_string()).is_connect_phase(),
                "{msg}"
            );
        }
        assert!(!UpstreamError::BodyTooLarge { limit: 1 }.is_connect_phase());
    }

    #[test]
    fn tunnel_work_timeout_is_not_connect_phase_but_setup_timeout_is() {
        // Setup timeout fires before dispatch: replay is safe.
        assert!(
            UpstreamError::Transport("proxy CONNECT timed out".to_string()).is_connect_phase()
        );
        // Work timeout wraps send_request: the origin may already
        // have processed the request, so replay could duplicate a
        // non-idempotent create. It must never classify connect-phase.
        assert!(
            !UpstreamError::Transport("tunnel request timed out".to_string()).is_connect_phase()
        );
    }

    fn cfg() -> Config {
        let dir = tempfile::tempdir().unwrap();
        // Explicit dir + pinned-empty process env: mutating
        // OMNIROUTE_DATA_DIR raced parallel config tests in this binary.
        let mut c =
            Config::load_with_process_env(dir.path().to_path_buf(), None, &|_| None).unwrap();
        // `openai-compatible-acme` is dynamic: the registry only knows the ids
        // that `static_registry()` lists, so a plain `openai-compatible-*` name
        // is not registered until someone adds one the way admin does.
        let reg = crate::registry::Registry::new(crate::registry::static_registry());
        reg.register_dynamic(
            "openai-compatible-acme",
            Some("https://acme.test/v1".into()),
            None,
            None,
            vec![],
        );
        c.credentials.insert(
            "anthropic".into(),
            crate::config::ProviderCredentials {
                api_key: Some("sk-ant".into()),
                ..Default::default()
            },
        );
        c.credentials.insert(
            "openai".into(),
            crate::config::ProviderCredentials {
                api_key: Some("sk-oai".into()),
                ..Default::default()
            },
        );
        c.credentials.insert(
            "gemini".into(),
            crate::config::ProviderCredentials {
                api_key: Some("g-key".into()),
                ..Default::default()
            },
        );
        c
    }

    #[test]
    fn upstream_error_scrub_uses_the_one_credential_family() {
        // Assignments the old prefix list leaked verbatim.
        for text in [
            "cookie=canary9f8e7d6c rejected",
            "auth: canary9f8e7d6c rejected",
            "\"master_key\": \"canary9f8e7d6c\" rejected",
            "connection_string=Server=db;Password=<redacted>",
            "key_value=canary9f8e7d6c rejected",
        ] {
            let scrubbed = scrub_credentials(text);
            assert!(!scrubbed.contains("canary9f8e7d6c"), "{text} -> {scrubbed}");
        }
        // Scheme-word values and short assignments the assignment
        // pass alone leaked (no-digit base64, letters-only bearer,
        // 3-char PIN).
        for (text, leaked) in [
            ("Authorization: Basic dXNlcjpwYXNz rejected", "dXNlcjpwYXNz"),
            ("\"authorization\": \"Basic dXNlcjpwYXNz\" rejected", "dXNlcjpwYXNz"),
            ("Authorization: Bearer abcdefghijklmnop rejected", "abcdefghijklmnop"),
            ("pin=123 rejected", "123"),
        ] {
            let scrubbed = scrub_credentials(text);
            assert!(!scrubbed.contains(leaked), "{text} -> {scrubbed}");
        }
        assert!(scrub_credentials("a basic understanding").contains("understanding"));
        // Scheme normalization: the previous token had to be
        // exactly `bearer`/`basic` and the value at least 4 chars,
        // so attached, quoted, colon-joined, short and
        // lowercase-basic credentials leaked verbatim.
        for (text, leaked) in [
            ("Authorization:Bearer canary9f8e rejected", "canary9f8e"),
            ("authorization:bearer canary9f8e rejected", "canary9f8e"),
            ("\"Authorization\":\"Bearer canary9f8e\" rejected", "canary9f8e"),
            ("Bearer: canary9f8e rejected", "canary9f8e"),
            ("'Bearer' canary9f8e rejected", "canary9f8e"),
            ("Bearer \"canary9f8e\" rejected", "canary9f8e"),
            ("Bearer x9z rejected", "x9z"),
            ("Basic x9z rejected", "x9z"),
            ("Basic abcdefgh rejected", "abcdefgh"),
            ("basic abcdefgh rejected", "abcdefgh"),
            ("Authorization:Basic abcdefgh rejected", "abcdefgh"),
            ("Basic: abcdefgh rejected", "abcdefgh"),
            ("Authorization:Bearer:canary9f8e rejected", "canary9f8e"),
            ("Basic:abcdefgh rejected", "abcdefgh"),
            ("Bearer - canary9f8e rejected", "canary9f8e"),
        ] {
            let scrubbed = scrub_credentials(text);
            assert!(!scrubbed.contains(leaked), "{text} -> {scrubbed}");
        }
        // English prose after a scheme word is not a credential.
        assert!(scrub_credentials("basic authentication is enabled")
            .contains("authentication"));
        assert!(scrub_credentials("Bearer required for this route").contains("required"));
        // A prose follower must not disarm the scheme for the
        // token after it: the credential rides behind the prose
        // word and leaked verbatim.
        for (text, leaked) in [
            ("Bearer authentication canary9f8e rejected", "canary9f8e"),
            ("basic authentication canary9f8e rejected", "canary9f8e"),
            ("Bearer: authentication canary9f8e rejected", "canary9f8e"),
            ("Bearer required canary9f8e rejected", "canary9f8e"),
        ] {
            let scrubbed = scrub_credentials(text);
            assert!(!scrubbed.contains(leaked), "{text} -> {scrubbed}");
        }
        assert!(scrub_credentials("basic authentication is enabled")
            .contains("enabled"));
        // Structured details: credential-shaped keys drop by the
        // shared predicate, non-secret identifiers survive.
        let details = scrub_error_details(
            &json!({
                "auth": "canary9f8e7d6c",
                "cookie": "canary9f8e7d6c",
                "session": "canary9f8e7d6c",
                "signature": "canary9f8e7d6c",
                "webhook": "canary9f8e7d6c",
                "connection_string": "canary9f8e7d6c",
                "private": "canary9f8e7d6c",
                "basic_auth": "canary9f8e7d6c",
                "app_salt": "canary9f8e7d6c",
                "public_key": "publicmaterial123",
                "monkey": "banana123456",
                "reason": "quota exceeded",
            }),
            0,
        );
        let text = details.to_string();
        assert!(!text.contains("canary9f8e7d6c"), "{text}");
        assert!(text.contains("publicmaterial123"), "{text}");
        assert!(text.contains("banana123456"), "{text}");
        assert!(text.contains("quota exceeded"), "{text}");
    }

    #[test]
    fn placeholder_bases_and_search_chat_are_refused_locally() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let openai = reg.get("openai").unwrap();
        for base in [
            "https://api.example.com/accounts/{account}/v1",
            "https://{region}.api.example.com/v1",
        ] {
            let err = build_upstream_request(
                &c, &reg, &openai, "openai", "gpt-4o", false,
                Some("sk-test".into()), Some(base.into()),
            )
            .unwrap_err();
            assert!(err.message.contains("placeholder"), "{base}: {}", err.message);
        }
        let tavily = reg.get("tavily").unwrap();
        let err = build_upstream_request(
            &c, &reg, &tavily, "tavily", "search", false,
            Some("sk-test".into()), None,
        )
        .unwrap_err();
        assert!(err.message.contains("/v1/search"), "{}", err.message);
    }

    #[test]
    fn api_root_agrees_across_chat_aux_and_models() {
        for (base, root) in [
            ("https://api.dify.ai", "https://api.dify.ai/v1"),
            ("https://api.deepinfra.com/v1/openai/chat/completions", "https://api.deepinfra.com/v1/openai"),
            ("https://opengateway.gitlawb.com/v1/xiaomi-mimo", "https://opengateway.gitlawb.com/v1/xiaomi-mimo"),
            ("https://api.openai.com/v1/chat/completions", "https://api.openai.com/v1"),
            ("https://generativelanguage.googleapis.com/v1beta/models", "https://generativelanguage.googleapis.com/v1beta"),
        ] {
            assert_eq!(api_root(base), root, "{base}");
        }
        assert_eq!(
            normalize_openai_chat_url("https://opengateway.gitlawb.com/v1/xiaomi-mimo"),
            "https://opengateway.gitlawb.com/v1/xiaomi-mimo/chat/completions"
        );
        assert_eq!(
            normalize_openai_chat_url("https://api.dify.ai"),
            "https://api.dify.ai/v1/chat/completions"
        );
    }

    #[test]
    fn compatible_providers_require_a_base_url() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        // A compatible connection with no stored baseUrl never reaches the
        // public OpenAI/Anthropic API: registration keeps no base and the
        // executor refuses the request instead of shipping the stored key
        // upstream (#13452).
        reg.register_dynamic(
            "openai-compatible-missing",
            None,
            None,
            None,
            vec!["m".into()],
        );
        let missing = reg.get("openai-compatible-missing").unwrap();
        assert!(missing.is_compatible);
        assert!(missing.base_url.is_empty());
        let err = build_upstream_request(
            &c,
            &reg,
            &missing,
            "openai-compatible-missing",
            "m",
            false,
            Some("sk-leak".into()),
            None,
        )
        .unwrap_err();
        assert_eq!(err.status, 500);
        assert_eq!(
            err.message,
            "provider node \"openai-compatible-missing\" has no baseUrl — node missing or connection not hydrated"
        );

        reg.register_dynamic(
            "anthropic-compatible-blank",
            Some("   ".into()),
            None,
            None,
            vec![],
        );
        let blank = reg.get("anthropic-compatible-blank").unwrap();
        let err = build_upstream_request(
            &c,
            &reg,
            &blank,
            "anthropic-compatible-blank",
            "m",
            false,
            Some("sk-leak".into()),
            None,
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
            &c,
            &reg,
            &local,
            "openai-compatible-local",
            "m",
            false,
            Some("sk-x".into()),
            Some(local.base_url.clone()),
        )
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:9999/v1/chat/completions");

        // Static providers are untouched: they keep the public-API default.
        let openai = reg.get("openai").unwrap();
        assert!(!openai.is_compatible);
        let (url, _) =
            build_upstream_request(&c, &reg, &openai, "openai", "gpt-4o", false, None, None)
                .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
    }

    #[test]
    fn decode_upstream_text_honours_charset_and_bom() {
        // iso-8859-1 e-acute, not replacement-char mojibake.
        let text = decode_upstream_text(
            b"caf\xe9",
            Some("application/json; charset=iso-8859-1"),
        )
        .unwrap();
        assert_eq!(text, "caf\u{e9}");
        // UTF-8 BOM stripped.
        let text = decode_upstream_text(
            b"\xef\xbb\xbf{\"ok\":true}",
            Some("application/json; charset=utf-8"),
        )
        .unwrap();
        assert_eq!(text, "{\"ok\":true}");
        // UTF-16LE with BOM, declared and sniffed.
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("hi".encode_utf16().flat_map(|u| u.to_le_bytes()))
            .collect();
        assert_eq!(
            decode_upstream_text(&utf16, Some("application/json; charset=utf-16")).unwrap(),
            "hi"
        );
        assert_eq!(decode_upstream_text(&utf16, None).unwrap(), "hi");
        // Unknown declared charset errors honestly.
        assert!(decode_upstream_text(b"hi", Some("text/plain; charset=shift_jis")).is_err());
    }

    #[test]
    fn upstream_error_preserves_plain_text_diagnostic() {
        let error = upstream_error_with_text(
            400,
            None,
            Some("stream_options is only valid with stream=true"),
        );
        assert_eq!(error.status, 400);
        assert_eq!(
            error.message,
            "stream_options is only valid with stream=true"
        );
    }

    #[test]
    fn upstream_error_preserves_structured_code_and_type() {
        // OpenAI-style: the quota code must survive, not collapse to the
        // generic 429 mapping.
        let error = upstream_error(
            429,
            Some(serde_json::json!({"error": {"message": "quota", "type": "insufficient_quota", "code": "insufficient_quota"}})),
        );
        assert_eq!(error.code, "insufficient_quota");
        assert_eq!(error.etype, "insufficient_quota");
        // Anthropic-style: type only, no code — type stands, code falls back.
        let error = upstream_error(
            529,
            Some(serde_json::json!({"type": "error", "error": {"type": "overloaded_error", "message": "busy"}})),
        );
        assert_eq!(error.etype, "overloaded_error");
        assert_eq!(error.message, "busy");
        // Gemini-style: canonical status string is the code.
        let error = upstream_error(
            429,
            Some(serde_json::json!({"error": {"code": 429, "message": "quota", "status": "RESOURCE_EXHAUSTED"}})),
        );
        assert_eq!(error.code, "RESOURCE_EXHAUSTED");
        // Numeric code with no status string: generic mapping stands.
        for body in [
            serde_json::json!({"error": {"code": 429, "message": "quota"}}),
            serde_json::json!({"error": {"code": "429", "message": "quota"}}),
        ] {
            let error = upstream_error(429, Some(body));
            assert_eq!(error.code, "rate_limit_exceeded");
        }
        // Provider-private types do not replace the gateway taxonomy.
        let error = upstream_error(
            429,
            Some(serde_json::json!({"type": "error", "error": {"type": "FreeUsageLimitError", "message": "limit"}})),
        );
        assert_eq!(error.etype, "rate_limit_error");
        // Free-text / oversized identifiers are never trusted as code/type.
        let error = upstream_error(
            400,
            Some(serde_json::json!({"error": {"message": "bad", "type": "not a type!", "code": "x".repeat(100)}})),
        );
        assert_eq!(error.code, "bad_request");
        assert_eq!(error.etype, "invalid_request_error");
    }

    #[test]
    fn upstream_error_bounds_json_messages_like_plain_text() {
        let error = upstream_error(
            500,
            Some(serde_json::json!({"error": {"message": "x".repeat(5000)}})),
        );
        assert_eq!(error.message.chars().count(), 500);
    }

    #[test]
    fn openai_url_and_bearer() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("openai").unwrap();
        let (url, headers) =
            build_upstream_request(&c, &reg, &e, "openai", "gpt-4o", false, Some("sk-oai".into()), None).unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert!(headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-oai"));
    }

    #[test]
    fn anthropic_url_suffix_and_headers() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("anthropic").unwrap();
        let (url, headers) = build_upstream_request(
            &c,
            &reg,
            &e,
            "anthropic",
            "claude-sonnet-4-5",
            true,
            Some("sk-ant".into()),
            None,
        )
        .unwrap();
        assert!(url.starts_with("https://api.anthropic.com/v1/messages"));
        assert!(url.contains("beta=true"));
        assert!(url.contains("stream=true"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "x-api-key" && v == "sk-ant"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
    }

    #[test]
    fn gemini_url_shape() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("gemini").unwrap();
        let (url, headers) =
            build_upstream_request(&c, &reg, &e, "gemini", "gemini-2.5-flash", true, Some("g-key".into()), None)
                .unwrap();
        assert_eq!(
            url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
        );
        assert!(headers
            .iter()
            .any(|(k, v)| k == "x-goog-api-key" && v == "g-key"));

        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "gemini",
            "gemini-2.5-flash",
            false,
            None,
            None,
        )
        .unwrap();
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai-compatible-deepinfra",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
        assert_eq!(
            url,
            "https://api.deepinfra.com/v1/openai/v4/chat/completions"
        );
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai-compatible-no-slash",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai-compatible-traversal",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai-compatible-empty-path",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "anthropic-compatible-proxy",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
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
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "anthropic-compatible-cc-no-path",
            "m",
            false,
            None,
            Some(e.base_url.clone()),
        )
        .unwrap();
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
            &c,
            &reg,
            &e,
            "openai",
            "gpt-4o",
            false,
            None,
            Some("https://api.z.ai/api/coding/paas/v4/chat/completions".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.z.ai/api/coding/paas/v4/chat/completions");
        // .../v1 gains /chat/completions
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai",
            "gpt-4o",
            false,
            None,
            Some("https://api.openai.com/v1/".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        // bare hosts gain /v1/chat/completions
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai",
            "gpt-4o",
            false,
            None,
            Some("https://api.dify.ai".into()),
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
            &c,
            &reg,
            &e,
            "openai",
            "gpt-4o",
            false,
            Some("sk-managed".into()),
            Some("https://proxy.local/v1/".into()),
        )
        .unwrap();
        assert_eq!(url, "https://proxy.local/v1/chat/completions");
        assert!(headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-managed"));
        // A blank key override is a keyless account, not a cue to borrow
        // the provider config key (`sk-oai` in `cfg()`): no auth header.
        // A blank base still falls through to the registry default.
        let (url, headers) = build_upstream_request(
            &c,
            &reg,
            &e,
            "openai",
            "gpt-4o",
            false,
            Some("".into()),
            Some("  ".into()),
        )
        .unwrap();
        assert_eq!(url, "https://api.openai.com/v1/chat/completions");
        assert!(
            !headers.iter().any(|(k, _)| k == "authorization"),
            "keyless attempt must not borrow the config key: {headers:?}"
        );
    }

    #[test]
    fn keyless_attempt_never_borrows_the_provider_config_key() {
        // cfg() carries sk-oai/sk-ant/g-key config credentials. An attempt
        // resolved with no key (free/anonymous/keyless account) must send
        // no credential on any wire format.
        let c = cfg();
        let reg = Registry::new(static_registry());
        for (provider, model) in [
            ("openai", "gpt-4o"),
            ("anthropic", "claude-sonnet-4-5"),
            ("gemini", "gemini-2.5-flash"),
        ] {
            let e = reg.get(provider).unwrap();
            for key in [None, Some(String::new()), Some("   ".to_string())] {
                let (_, headers) =
                    build_upstream_request(&c, &reg, &e, provider, model, false, key, None)
                        .unwrap();
                assert!(
                    !headers.iter().any(|(k, v)| is_auth_header_name(k)
                        || v.contains("sk-oai") || v.contains("sk-ant") || v.contains("g-key")),
                    "{provider} keyless attempt leaked a credential: {headers:?}"
                );
            }
        }
    }

    #[test]
    fn auth_header_none_sends_no_key_and_no_empty_bearer() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        // A no-auth entry given a resolved key still sends nothing.
        let mut e = (*reg.get("openai").unwrap()).clone();
        e.auth_header = AuthHeader::None;
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "openai", "gpt-4o", false, Some("sk-paid".into()), None,
        )
        .unwrap();
        assert!(!headers.iter().any(|(k, _)| is_auth_header_name(k)), "{headers:?}");
        // Claude/Gemini wires honour None too.
        for provider in ["anthropic", "gemini"] {
            let mut e = (*reg.get(provider).unwrap()).clone();
            e.auth_header = AuthHeader::None;
            let (_, headers) = build_upstream_request(
                &c, &reg, &e, provider, "m", false, Some("sk-paid".into()), None,
            )
            .unwrap();
            assert!(!headers.iter().any(|(k, _)| is_auth_header_name(k)), "{provider}: {headers:?}");
        }
        // Blank/placeholder keys never become `Bearer `.
        let e = reg.get("openai").unwrap();
        for key in ["", "  ", "your-api-key", "changeme"] {
            let (_, headers) = build_upstream_request(
                &c, &reg, &e, "openai", "gpt-4o", false, Some(key.into()), None,
            )
            .unwrap();
            assert!(!headers.iter().any(|(k, _)| k == "authorization"), "{key:?}: {headers:?}");
        }
    }

    #[test]
    fn exactly_one_authorization_header_with_a_key() {
        // ollama-cloud carried a static `Authorization: Bearer` extra that
        // duplicated the real key with an empty token.
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("ollama-cloud").unwrap();
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "ollama-cloud", "gpt-oss:120b", false,
            Some("sk-cloud".into()), None,
        )
        .unwrap();
        let auth: Vec<_> = headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("authorization")).collect();
        assert_eq!(auth.len(), 1, "{headers:?}");
        assert_eq!(auth[0].1, "Bearer sk-cloud");
        // Even a hostile extra_headers auth entry cannot duplicate it.
        let mut e = (*e).clone();
        e.extra_headers.push(("Authorization".into(), "Bearer".into()));
        e.extra_headers.push(("x-api-key".into(), "sk-other".into()));
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "ollama-cloud", "gpt-oss:120b", false,
            Some("sk-cloud".into()), None,
        )
        .unwrap();
        assert_eq!(headers.iter().filter(|(k, _)| is_auth_header_name(k)).count(), 1, "{headers:?}");
    }

    #[test]
    fn opencode_free_public_credential_is_preserved() {
        // The free lane's literal `public` credential is load-bearing
        // fingerprint, not a placeholder: exactly one Bearer public.
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("opencode").unwrap();
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "opencode", "deepseek-v4.1-flash-free", true,
            Some("public".into()), None,
        )
        .unwrap();
        let auth: Vec<_> = headers.iter().filter(|(k, _)| k == "authorization").collect();
        assert_eq!(auth.len(), 1, "{headers:?}");
        assert_eq!(auth[0].1, "Bearer public");
    }

    /// A request with no User-Agent is refused by Cloudflare in front of some
    /// providers (`403 error code: 1010`), so the shared client must always
    /// identify itself. The opencode lanes override this with their official
    /// string; every other provider relies on the default.
    #[tokio::test]
    async fn the_shared_client_always_sends_a_user_agent() {
        // Inspect the wire, not the builder: `Client` exposes no accessor for
        // its default headers, so a listener is the only honest observation.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = tokio::io::AsyncReadExt::read(&mut socket, &mut buf).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).to_string()
        });
        let client = UpstreamClient::new(&cfg());
        // The reply is irrelevant; only the request head matters. An Err here
        // is expected: the peer reads the head and drops the socket.
        let _ = client.http().get(format!("http://{addr}/")).send().await;
        let head = seen.await.unwrap();
        let ua = head
            .lines()
            .find_map(|l| l.strip_prefix("user-agent: "))
            .unwrap_or_default();
        assert_eq!(
            ua, DEFAULT_USER_AGENT,
            "a missing User-Agent is not neutral (Cloudflare answers 1010): head={head:?}"
        );
    }

    #[test]
    fn opencode_go_synthesizes_required_session_headers() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("opencode-go").unwrap();
        let (_, headers) = build_upstream_request(
            &c,
            &reg,
            &e,
            "opencode-go",
            "glm-5.2",
            false,
            Some("sk-test".into()),
            None,
        )
        .unwrap();
        let header = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let session = header("x-opencode-session").unwrap();
        let request = header("x-opencode-request").unwrap();
        assert!(crate::opencode_free::is_canonical_session(session));
        assert!(request.starts_with("msg_") && request.len() == 30);
        for name in crate::opencode_free::SESSION_HEADER_NAMES {
            assert_eq!(header(name), Some(session), "{name}");
        }
        assert_eq!(header("x-opencode-client"), Some("cli"));
        assert_eq!(header("x-opencode-project"), Some("global"));
        assert_eq!(header("user-agent"), Some(crate::opencode_free::OFFICIAL_USER_AGENT));
    }

    #[test]
    fn opencode_inference_headers_omit_the_go_request_id() {
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("opencode").unwrap();
        let (_, headers) = build_upstream_request(
            &c,
            &reg,
            &e,
            "opencode",
            "deepseek-v4.1-flash-free",
            true,
            Some("public".into()),
            None,
        )
        .unwrap();
        let header = |name: &str| {
            headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        };
        let session = header("x-opencode-session").unwrap();
        assert!(crate::opencode_free::is_canonical_session(session));
        for name in crate::opencode_free::SESSION_HEADER_NAMES {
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
        let build = |api_type: StoredCompatApiType,
                     chat_path: Option<&str>,
                     base_override: Option<&str>| {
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
            build(StoredCompatApiType::None, None, Some("https://api.dify.ai")),
            "https://api.dify.ai/v1/chat/completions"
        );
    }

    // ---------- `_omnirouteForceResponsesUpstream` ----------

    fn mcp_body() -> Value {
        json!({
            "input": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "namespace", "name": "mcp"}]
        })
    }

    #[test]
    fn force_responses_needs_a_compatible_endpoint() {
        assert!(!should_force_responses_upstream(
            "openai", false,
            None,
            &mcp_body()
        ));
        assert!(should_force_responses_upstream(
            "openai-compatible-acme", true,
            None,
            &mcp_body()
        ));
    }

    #[test]
    fn force_responses_requires_a_responses_shaped_body() {
        let chat_shaped = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "namespace", "name": "mcp"}]
        });
        assert!(!should_force_responses_upstream(
            "openai-compatible-acme", true,
            None,
            &chat_shaped
        ));
        // `null` counts as present, matching JS `!== undefined`.
        let null_reasoning = json!({"reasoning": null, "tools": [{"type": "namespace"}]});
        assert!(should_force_responses_upstream(
            "openai-compatible-acme", true,
            None,
            &null_reasoning
        ));
    }

    #[test]
    fn force_responses_requires_a_trigger_tool() {
        let plain = json!({
            "input": [],
            "tools": [{"type": "function", "function": {"name": "f"}}]
        });
        assert!(!should_force_responses_upstream(
            "openai-compatible-acme", true,
            None,
            &plain
        ));
        let search = json!({
            "input": [],
            "tools": [{"type": "tool_search_web"}]
        });
        assert!(should_force_responses_upstream(
            "openai-compatible-acme", true,
            None,
            &search
        ));
    }

    #[test]
    fn force_responses_honours_the_chat_opt_out() {
        // The operator explicitly picked the chat wire: do not override.
        assert!(!should_force_responses_upstream(
            "openai-compatible-acme", true,
            Some("chat"),
            &mcp_body()
        ));
    }

    #[test]
    fn force_responses_skips_connections_already_on_responses() {
        assert!(!should_force_responses_upstream(
            "openai-compatible-acme", true,
            Some("responses"),
            &mcp_body()
        ));
    }

    #[test]
    fn force_responses_rewriter_defers_to_chat_path() {
        let mut entry = RegistryEntry {
            id: "openai-compatible-acme".into(),
            aliases: vec![],
            format: Format::OpenAI,
            base_url: "https://acme.example/v1".into(),
            auth_header: AuthHeader::Bearer,
            auth_type: crate::registry::AuthType::ApiKey,
            is_local: false,
            force_stream: false,
            url_suffix: "".into(),
            extra_headers: Vec::new(),
            default_models: vec![],
            chat_path: None,
            is_cc: false,
            passthrough_models: false,
            compatible_api_type: StoredCompatApiType::None,
            is_compatible: true,
            requires_plain_string_content: false,
        requires_base_url: false,
        };
        entry.chat_path = Some("/custom".into());
        assert_eq!(
            with_forced_responses_upstream(
                &entry,
                "openai-compatible-acme",
                None,
                &mcp_body(),
                false
            ),
            None,
            "an explicit chat_path wins over the forced /responses surface"
        );
        entry.chat_path = None;
        assert_eq!(
            with_forced_responses_upstream(
                &entry,
                "openai-compatible-acme",
                None,
                &mcp_body(),
                false
            ),
            Some(Format::OpenAIResponses)
        );
    }

    #[test]
    fn force_responses_rewriter_reaches_the_responses_url() {
        let entry = RegistryEntry {
            id: "openai-compatible-acme".into(),
            aliases: vec![],
            format: Format::OpenAI,
            base_url: "https://acme.example/v1".into(),
            auth_header: AuthHeader::Bearer,
            auth_type: crate::registry::AuthType::ApiKey,
            is_local: false,
            force_stream: false,
            url_suffix: "".into(),
            extra_headers: Vec::new(),
            default_models: vec![],
            chat_path: None,
            is_cc: false,
            passthrough_models: false,
            compatible_api_type: StoredCompatApiType::None,
            is_compatible: true,
            requires_plain_string_content: false,
        requires_base_url: false,
        };
        let mut forced = entry.clone();
        forced.format = Format::OpenAIResponses;
        let c = cfg();
        let reg = Registry::new(static_registry());
        reg.register_dynamic(
            "openai-compatible-acme".into(),
            Some("https://acme.test/v1".into()),
            None,
            None,
            vec![],
        );
        let (url, _) = build_upstream_request(
            &c,
            &reg,
            &forced,
            "openai-compatible-acme",
            "acme-1",
            false,
            Some("sk-test".into()),
            Some("https://acme.test/v1".into()),
        )
        .unwrap();
        assert_eq!(url, "https://acme.test/v1/responses");
        assert!(
            !url.contains("/chat/completions"),
            "a forced entry must never be sent to /chat/completions"
        );
    }

    #[test]
    fn operator_flag_forces_without_a_trigger_tool() {
        let entry = RegistryEntry {
            id: "openai-compatible-acme".into(),
            aliases: vec![],
            format: Format::OpenAI,
            base_url: "https://acme.example/v1".into(),
            auth_header: AuthHeader::Bearer,
            auth_type: crate::registry::AuthType::ApiKey,
            is_local: false,
            force_stream: false,
            url_suffix: "".into(),
            extra_headers: Vec::new(),
            default_models: vec![],
            chat_path: None,
            is_cc: false,
            passthrough_models: false,
            compatible_api_type: StoredCompatApiType::None,
            is_compatible: true,
            requires_plain_string_content: false,
        requires_base_url: false,
        };
        let plain = json!({"messages": [{"role": "user", "content": "hi"}]});
        assert_eq!(
            with_forced_responses_upstream(&entry, "openai-compatible-acme", None, &plain, true),
            Some(Format::OpenAIResponses)
        );
    }

    fn stream_response(chunks: Vec<std::io::Result<Bytes>>) -> UpstreamResponse {
        UpstreamResponse {
            status: reqwest::StatusCode::OK,
            headers: reqwest::header::HeaderMap::new(),
            body: UpstreamBody::Stream(Box::pin(futures::stream::iter(chunks))),
        }
    }

    #[tokio::test]
    async fn oversized_success_body_is_an_error_not_a_truncation() {
        // One chunk past the cap, and many chunks accumulating past it:
        // both fail the attempt instead of buffering or truncating.
        let resp = stream_response(vec![Ok(Bytes::from(vec![b'x'; 1025]))]);
        let err = resp.text_capped(1024).await.unwrap_err();
        assert!(matches!(err, UpstreamError::BodyTooLarge { limit: 1024 }), "{err}");

        let resp = stream_response(vec![
            Ok(Bytes::from(vec![b'x'; 600])),
            Ok(Bytes::from(vec![b'x'; 600])),
        ]);
        assert!(matches!(
            resp.bytes().await,
            Ok(_) // under the real success cap: accumulation itself is fine
        ));
        let resp = stream_response(vec![
            Ok(Bytes::from(vec![b'x'; 600])),
            Ok(Bytes::from(vec![b'x'; 600])),
        ]);
        assert!(matches!(
            resp.text_capped(1024).await.unwrap_err(),
            UpstreamError::BodyTooLarge { .. }
        ));
    }

    #[tokio::test]
    async fn oversized_error_body_truncates_with_a_marker() {
        let resp = stream_response(vec![Ok(Bytes::from(vec![b'e'; MAX_ERROR_BODY_BYTES + 5000]))]);
        let text = resp.error_text().await.unwrap();
        assert!(text.len() < MAX_ERROR_BODY_BYTES + 100, "{}", text.len());
        assert!(text.contains("[truncated: upstream error body exceeded"), "{text:.80}");
    }

    #[tokio::test]
    async fn body_read_errors_propagate_instead_of_an_empty_body() {
        let resp = stream_response(vec![
            Ok(Bytes::from_static(b"partial")),
            Err(std::io::Error::other("connection reset")),
        ]);
        assert!(resp.text().await.is_err());
        let resp = stream_response(vec![Err(std::io::Error::other("connection reset"))]);
        assert!(resp.error_text().await.is_err());
    }

    #[tokio::test]
    async fn sniff_sse_replays_an_oversized_first_chunk_whole() {
        let mut payload = b"data: {\"a\":1}\n\n".to_vec();
        payload.extend(vec![b'x'; 100_000]);
        let resp = stream_response(vec![Ok(Bytes::from(payload.clone()))]);
        let sniffed = resp.sniff_sse().await.unwrap();
        assert_eq!(
            sniffed.headers().get(reqwest::header::CONTENT_TYPE).unwrap(),
            "text/event-stream"
        );
        let body = sniffed.bytes().await.unwrap();
        assert_eq!(&body[..], &payload[..], "every byte is retained exactly once");
    }

    #[test]
    fn command_code_attempts_carry_a_session_header() {
        // From 2026-12-23 Command Code 400s GOAT/Pro/Max Provider API
        // requests with no session id. Every attempt built here (chat,
        // probe, sync) must carry exactly one; chat overwrites the
        // value with a conversation-stable one.
        let c = cfg();
        let reg = Registry::new(static_registry());
        let e = reg.get("command-code").unwrap();
        let session_values = |headers: &[(String, String)]| -> Vec<String> {
            headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(COMMAND_CODE_SESSION_HEADER))
                .map(|(_, v)| v.clone())
                .collect()
        };
        let (url, headers) = build_upstream_request(
            &c, &reg, &e, "command-code", "deepseek/deepseek-v4-flash-fast",
            false, Some("sk-cc".into()), None,
        )
        .unwrap();
        assert_eq!(url, "https://api.commandcode.ai/provider/v1/chat/completions");
        let values = session_values(&headers);
        assert_eq!(values.len(), 1, "{headers:?}");
        assert!(uuid::Uuid::parse_str(&values[0]).is_ok(), "{values:?}");
        // Single-shot builds get a fresh value each (probe semantics).
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "command-code", "deepseek/deepseek-v4-flash-fast",
            false, Some("sk-cc".into()), None,
        )
        .unwrap();
        assert_ne!(session_values(&headers), values);
        // A compatible-family node pointed at the Command Code host is
        // covered even though its provider id is not `command-code`.
        let openai = reg.get("openai").unwrap();
        let (_, headers) = build_upstream_request(
            &c, &reg, &openai, "openai-compatible-cc", "m", false,
            Some("sk-cc".into()),
            Some("https://api.commandcode.ai/provider/v1".into()),
        )
        .unwrap();
        assert_eq!(session_values(&headers).len(), 1, "{headers:?}");
        // Other providers never see the header.
        let (_, headers) = build_upstream_request(
            &c, &reg, &openai, "openai", "gpt-4o", false,
            Some("sk-oai".into()), None,
        )
        .unwrap();
        assert!(session_values(&headers).is_empty(), "{headers:?}");
        // A static extra header is respected, not duplicated.
        let mut e = (*e).clone();
        e.extra_headers
            .push((COMMAND_CODE_SESSION_HEADER.into(), "operator-fixed".into()));
        let (_, headers) = build_upstream_request(
            &c, &reg, &e, "command-code", "m", false,
            Some("sk-cc".into()), None,
        )
        .unwrap();
        assert_eq!(session_values(&headers), vec!["operator-fixed".to_string()]);
        // The chat-path overwrite replaces, never appends a second.
        let mut headers = headers;
        set_command_code_session_header(&mut headers, "omni-stable");
        assert_eq!(session_values(&headers), vec!["omni-stable".to_string()]);
    }
}
