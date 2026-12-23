//! Request-body extraction for the model-facing endpoints.
//!
//! `axum::body::Bytes` buffers the whole body and rejects anything over the
//! router's `DefaultBodyLimit` with a bare text `413` — a response agent
//! clients classify as an unretryable bad request. Long agent contexts are a
//! *context size* problem, so the rejection is re-rendered in the OpenAI error
//! shape naming a context bound, which lets a client that owns context
//! compaction shrink the conversation and retry the turn.

use crate::errors::ApiError;
use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::header::{CONTENT_ENCODING, CONTENT_LENGTH};
use axum::response::{IntoResponse, Response};

/// Parse a JSON request body strictly: duplicate top-level keys
/// and a UTF-8 BOM are 400s naming `body` (parser-differential
/// leniency vs any front proxy), as is everything else malformed
/// — lone surrogates included — never a forwarded-upstream 502.
pub fn parse_json_body(bytes: &[u8]) -> Result<serde_json::Value, ApiError> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err(ApiError::invalid_param(
            "body",
            "JSON body must not start with a UTF-8 BOM",
        ));
    }
    if let Some(field) = crate::duplicate_top_level_key(bytes) {
        return Err(ApiError::invalid_param(
            "body",
            format!("duplicate field '{field}' in JSON body"),
        ));
    }
    serde_json::from_slice(bytes).map_err(|e| {
        ApiError::invalid_param(
            "body",
            format!(
                "invalid JSON body at line {} column {}",
                e.line(),
                e.column()
            ),
        )
    })
}

#[allow(clippy::result_large_err)]
pub fn require_json_content_type(headers: &axum::http::HeaderMap) -> Result<(), ApiError> {
    let Some(raw) = headers.get(axum::http::header::CONTENT_TYPE) else {
        return Ok(());
    };
    let Ok(raw) = raw.to_str() else {
        return Err(ApiError::new(415, "content-type must be application/json"));
    };
    let media = raw.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    if media == "application/json" || media.ends_with("+json") {
        Ok(())
    } else {
        Err(ApiError::new(415, "content-type must be application/json"))
    }
}

/// Request body cap, mirrored into request extensions by the router so the
/// rejection path can report the configured limit.
#[derive(Debug, Clone, Copy)]
pub struct MaxBodyBytes(pub usize);

/// `Bytes` with an OpenAI-shaped over-limit rejection.
pub struct ApiBytes(pub Bytes);

fn decode_gzip(bytes: &[u8], cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut decoder = flate2::read::MultiGzDecoder::new(bytes);
    // Chunked with early abort at cap+1: read_to_end's growth
    // doubling held ~2.5x the cap for a rejected bomb.
    let mut out = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let read = decoder.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        let take = read.min(cap + 1 - out.len().min(cap + 1));
        out.extend_from_slice(&chunk[..take]);
        if out.len() > cap {
            break;
        }
    }
    Ok(out)
}

/// Idle bound between body chunks. A client that sends complete
/// headers then drips its body held a connection permit (and up to
/// the body cap in buffered bytes) indefinitely: the header timeout
/// never covered the body. 30s between chunks is generous for any
/// real upload on a slow link while closing the indefinite hold.
const BODY_CHUNK_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

/// Minimum sustained body rate after a grace window (R27-G G6):
/// dripping 1 byte every 29 s defeated the idle bound and held a
/// connection permit indefinitely. Allowance = grace + bytes/rate,
/// so a genuine slow upload (even 10 KB/s) never trips it, while a
/// drip exhausts its grace and is cut with 408.
const BODY_GRACE: std::time::Duration = std::time::Duration::from_secs(60);
const BODY_MIN_RATE_BPS: u64 = 1024;

fn body_allowance(received: usize) -> std::time::Duration {
    BODY_GRACE + std::time::Duration::from_secs(received as u64 / BODY_MIN_RATE_BPS)
}

/// Oversized-body drain budget. Draining exists so a client that
/// slightly overshot still reads its 413 instead of a reset; it is
/// not a service for absorbing arbitrary uploads. The old bound
/// (64 MiB / 10 s per request, unbounded concurrency) let N
/// clients pin N connections and bandwidth for the full window —
/// a drain DoS. Now: drain only a modest excess (declared excess
/// or mid-stream remainder up to 8 MiB), at most 8 drains at once
/// process-wide, 5 s total, 2 s idle. Anything bigger answers 413
/// immediately and closes.
const DRAIN_MAX_BYTES: usize = 8 * 1024 * 1024;
const DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const DRAIN_CHUNK_IDLE: std::time::Duration = std::time::Duration::from_secs(2);
const DRAIN_MAX_CONCURRENT: usize = 8;

fn drain_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    SLOTS.get_or_init(|| tokio::sync::Semaphore::new(DRAIN_MAX_CONCURRENT))
}

/// Whether an oversized body is worth draining at all: known
/// excess within budget, or unknown (mid-stream) remainder.
fn drain_worthwhile(declared_excess: Option<usize>) -> bool {
    declared_excess.is_none_or(|excess| excess <= DRAIN_MAX_BYTES)
}

async fn drain_body(body: &mut axum::body::Body) {
    use http_body_util::BodyExt as _;
    // No slot = answer immediately; queueing drains is the DoS.
    let Ok(_permit) = drain_slots().try_acquire() else {
        return;
    };
    let started = tokio::time::Instant::now();
    let mut drained = 0usize;
    loop {
        if drained > DRAIN_MAX_BYTES || started.elapsed() > DRAIN_TIMEOUT {
            return;
        }
        let remaining = DRAIN_TIMEOUT.saturating_sub(started.elapsed());
        match tokio::time::timeout(DRAIN_CHUNK_IDLE.min(remaining), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    drained = drained.saturating_add(data.len());
                }
            }
            _ => return,
        }
    }
}

impl<S> FromRequest<S> for ApiBytes
where
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        use http_body_util::BodyExt as _;
        let declared = req
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        let limit = req.extensions().get::<MaxBodyBytes>().map(|m| m.0);
        // The rejection renders before any handler runs, so the inbound
        // shape comes from the path: Anthropic clients get Anthropic's
        // envelope even for an over-limit body.
        let path = req.uri().path().to_string();
        let format = crate::format::detect_format_from_endpoint(&path);
        let context_bound = matches!(
            path.as_str(),
            "/v1/chat/completions" | "/v1/completions" | "/v1/messages"
                | "/v1/messages/count_tokens" | "/v1/responses"
        );
        // File/upload surfaces legitimately exceed the chat body cap
        // (OpenAI files allow 512MiB); the cap stays for everything else.
        let cap = if path == "/v1/files"
            || path.starts_with("/v1/uploads")
        {
            512 * 1024 * 1024
        } else {
            limit.unwrap_or(crate::config::DEFAULT_MAX_BODY_BYTES)
        };
        if declared.is_some_and(|d| d > cap) {
            let expects_continue = req
                .headers()
                .get(axum::http::header::EXPECT)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"));
            if !expects_continue
                && drain_worthwhile(declared.map(|d| d.saturating_sub(cap)))
            {
                let mut body = req.into_body();
                drain_body(&mut body).await;
            }
            return Err(
                ApiError::request_too_large_for(cap, declared, context_bound)
                    .into_response_for(format),
            );
        }
        let encoding = req
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().to_ascii_lowercase());
        let mut body = req.into_body();
        let mut buf: Vec<u8> = Vec::with_capacity(declared.unwrap_or(0).min(cap).min(1024 * 1024));
        let started = tokio::time::Instant::now();
        loop {
            let remaining = body_allowance(buf.len()).saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(ApiError::new(
                    408,
                    "request body read timed out (slow body)",
                )
                .into_response_for(format));
            }
            match tokio::time::timeout(BODY_CHUNK_IDLE.min(remaining), body.frame()).await {
                Err(_) => {
                    return Err(ApiError::new(
                        408,
                        "request body read timed out (slow body)",
                    )
                    .into_response_for(format));
                }
                Ok(None) => break,
                Ok(Some(Err(e))) => {
                    return Err(ApiError::new(
                        400,
                        format!("request body read failed: {e}"),
                    )
                    .into_response_for(format));
                }
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        if buf.len() + data.len() > cap {
                            let received = buf.len() + data.len();
                            drain_body(&mut body).await;
                            return Err(ApiError::request_too_large_for(
                                cap,
                                Some(received),
                                context_bound,
                            )
                            .into_response_for(format));
                        }
                        buf.extend_from_slice(&data);
                    }
                }
            }
        }
        let bytes = Bytes::from(buf);
        match encoding.as_deref() {
            None | Some("") | Some("identity") => Ok(Self(bytes)),
            Some("gzip") | Some("x-gzip") => {
                // Decompressed size is capped at the same body
                // limit: a zip bomb must not expand past the cap
                // the compressed form was admitted under. Decode
                // always runs on a blocking thread: the old
                // compressed-size threshold let a 7.9 KB bomb
                // expanding to 8 MB burn 2.1 s on a tokio worker
                // (R27-G G5); expansion ratio is unknowable upfront.
                let owned = bytes.clone();
                let decoded = tokio::task::spawn_blocking(move || decode_gzip(&owned, cap))
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                match decoded {
                    Ok(out) if out.len() > cap => Err(
                        ApiError::request_too_large(cap, Some(out.len()))
                            .into_response_for(format),
                    ),
                    Ok(out) => Ok(Self(Bytes::from(out))),
                    Err(e) => Err(ApiError::new(
                        400,
                        format!("invalid gzip request body: {e}"),
                    )
                    .into_response_for(format)),
                }
            }
            Some(other) => Err(ApiError::new(
                415,
                format!(
                    "unsupported content-encoding '{other}'; send identity or gzip"
                ),
            )
            .into_response_for(format)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DEFAULT_MAX_BODY_BYTES;

    #[test]
    fn body_allowance_cuts_drips_but_not_slow_uploads() {
        // 1 byte per 29 s: after grace, allowance barely grows.
        assert!(body_allowance(3) < std::time::Duration::from_secs(61));
        // 1 MB at 10 KB/s takes ~100 s; allowance is far beyond.
        assert!(body_allowance(1024 * 1024) > std::time::Duration::from_secs(600));
    }

    #[test]
    fn drain_only_for_modest_excess() {
        assert!(drain_worthwhile(None));
        assert!(drain_worthwhile(Some(1024)));
        assert!(drain_worthwhile(Some(DRAIN_MAX_BYTES)));
        assert!(!drain_worthwhile(Some(DRAIN_MAX_BYTES + 1)));
        assert!(!drain_worthwhile(Some(512 * 1024 * 1024)));
    }

    #[test]
    fn gzip_decode_caps_expansion() {
        use std::io::Write as _;
        let mut encoder =
            flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(&vec![b'x'; 1_000_000]).unwrap();
        let bomb = encoder.finish().unwrap();
        assert!(bomb.len() < 10_000, "high-ratio fixture");
        let out = decode_gzip(&bomb, 100_000).unwrap();
        assert_eq!(out.len(), 100_001, "decode stops at cap+1");
    }

    #[test]
    fn over_limit_error_names_a_context_bound() {
        let e = ApiError::request_too_large(DEFAULT_MAX_BODY_BYTES, Some(DEFAULT_MAX_BODY_BYTES + 1));
        assert_eq!(e.status, 413);
        assert_eq!(e.code, "context_length_exceeded");
        let message = e.to_json()["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains("maximum context length"), "{message}");
        assert!(message.contains(&(DEFAULT_MAX_BODY_BYTES + 1).to_string()), "{message}");
    }
}
