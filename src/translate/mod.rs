//! Format translation (parity: `open-sse/translator/*`, hub-and-spoke).
//!
//! Only the `openai ⇄ claude` and `openai ⇄ gemini` spokes plus the
//! `openai-responses` request/response mapping are implemented — they cover
//! the core `/v1/chat/completions`, `/v1/messages`, `/v1/responses` surface.
//! `schema_guard` mirrors the `coerceToolSchemas` / `sanitizeToolDescriptions`
//! pre-serialisation pass that upstream applies to every translated body.

pub mod deepseek;
pub mod gemini;
pub mod helpers;
pub mod openai_claude;
pub mod responses;
pub mod schema_guard;
pub mod stream;

#[cfg(test)]
mod schema_guard_tests;
