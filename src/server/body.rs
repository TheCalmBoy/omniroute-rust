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

/// Parse a JSON request body: a UTF-8 BOM is tolerated (several
/// Windows-era clients emit one), everything else malformed — lone
/// surrogates included — is a graceful 400 naming `body`, never a
/// forwarded-upstream 502.
pub fn parse_json_body(bytes: &[u8]) -> Result<serde_json::Value, ApiError> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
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

/// Request body cap, mirrored into request extensions by the router so the
/// rejection path can report the configured limit.
#[derive(Debug, Clone, Copy)]
pub struct MaxBodyBytes(pub usize);

/// `Bytes` with an OpenAI-shaped over-limit rejection.
pub struct ApiBytes(pub Bytes);

fn decode_gzip(bytes: &[u8], cap: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read as _;
    let mut decoder = flate2::read::MultiGzDecoder::new(bytes);
    let mut out = Vec::new();
    decoder
        .by_ref()
        .take(cap as u64 + 1)
        .read_to_end(&mut out)?;
    Ok(out)
}

/// Idle bound between body chunks. A client that sends complete
/// headers then drips its body held a connection permit (and up to
/// the body cap in buffered bytes) indefinitely: the header timeout
/// never covered the body. 30s between chunks is generous for any
/// real upload on a slow link while closing the indefinite hold.
const BODY_CHUNK_IDLE: std::time::Duration = std::time::Duration::from_secs(30);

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
        let mut buf: Vec<u8> = Vec::with_capacity(declared.unwrap_or(0).min(cap));
        loop {
            match tokio::time::timeout(BODY_CHUNK_IDLE, body.frame()).await {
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
                            return Err(ApiError::request_too_large_for(
                                cap,
                                Some(buf.len() + data.len()),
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
                // the compressed form was admitted under. Large
                // bodies decode on a blocking thread, not a
                // tokio worker.
                let decoded = if bytes.len() > 64 * 1024 {
                    let owned = bytes.clone();
                    tokio::task::spawn_blocking(move || decode_gzip(&owned, cap))
                        .await
                        .unwrap_or_else(|e| {
                            Err(std::io::Error::other(e.to_string()))
                        })
                } else {
                    decode_gzip(&bytes, cap)
                };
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
    fn over_limit_error_names_a_context_bound() {
        let e = ApiError::request_too_large(DEFAULT_MAX_BODY_BYTES, Some(DEFAULT_MAX_BODY_BYTES + 1));
        assert_eq!(e.status, 413);
        assert_eq!(e.code, "context_length_exceeded");
        let message = e.to_json()["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains("maximum context length"), "{message}");
        assert!(message.contains(&(DEFAULT_MAX_BODY_BYTES + 1).to_string()), "{message}");
    }
}
