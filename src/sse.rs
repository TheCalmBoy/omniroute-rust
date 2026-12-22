//! SSE parsing/serialization primitives (parity: `open-sse/utils/stream.ts`,
//! `open-sse/utils/earlyStreamKeepalive.ts`).
//!
//! Frames are `<event: name>\ndata: payload\n\n`; keepalive uses an SSE
//! comment `: keepalive` which every compliant client ignores.
//! Upstream `id:`/`retry:` fields are parsed-and-dropped and inbound
//! `Last-Event-ID` resume is not supported: a gateway stream cannot
//! resume an upstream generation, so clients restart the request.

use bytes::Bytes;
use serde_json::Value;

/// One parsed SSE event.
#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

impl SseEvent {
    pub fn parse_data_json(&self) -> Option<Value> {
        serde_json::from_str(&self.data).ok()
    }
}

/// Largest single SSE line retained. A delta/tool-argument line is far
/// smaller; past this the upstream is broken or hostile and the attempt
/// fails instead of buffering without bound.
pub const MAX_SSE_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Largest accumulated `data:` payload for one event (multi-line events
/// included).
pub const MAX_SSE_EVENT_BYTES: usize = 4 * 1024 * 1024;

/// An upstream SSE stream exceeded a retention cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SseError {
    #[error("upstream SSE line exceeded the {MAX_SSE_LINE_BYTES}-byte limit")]
    LineTooLarge,
    #[error("upstream SSE event exceeded the {MAX_SSE_EVENT_BYTES}-byte limit")]
    EventTooLarge,
}

/// Incremental SSE parser over raw upstream bytes.
#[derive(Default, Debug)]
pub struct SseParser {
    /// Raw bytes of the current partial line, not text: a multi-byte
    /// character split across two upstream chunks must not be decoded
    /// until it is whole. Decoding each chunk with `from_utf8_lossy`
    /// wrote U+FFFD in the middle of every CJK payload that crossed a
    /// chunk boundary. Bounded by [`MAX_SSE_LINE_BYTES`].
    buf: Vec<u8>,
    cur_event: Option<String>,
    cur_data: String,
    /// True when we saw a data line since the last flush.
    saw_data: bool,
    /// The previous chunk ended on a bare `\r`: if the next chunk opens
    /// with `\n` that pair was one CRLF terminator split across chunks,
    /// not a line ending plus a blank line (which would dispatch the
    /// event early and split multi-line data).
    skip_lf: bool,
    /// A BOM is framing only before the very first line; stripping it
    /// from every line corrupted payloads that legitimately start a
    /// line with U+FEFF.
    saw_first_line: bool,
}

impl SseParser {
    /// Feed one transport chunk. The chunk is scanned line by line rather
    /// than appended whole, so a chunk carrying many small events is fine
    /// while a single line/event past the cap is an error the caller
    /// turns into a failed attempt — never silent truncation.
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, SseError> {
        let mut events = Vec::new();
        let mut rest = chunk;
        if self.skip_lf && !rest.is_empty() {
            self.skip_lf = false;
            if rest[0] == b'\n' {
                rest = &rest[1..];
            }
        }
        // SSE line endings may be LF, CRLF or a bare CR. Scanning only
        // for `\n` left a CR-only upstream buffering until the line cap
        // or the idle timeout, however complete its events were.
        while let Some(pos) = rest.iter().position(|b| *b == b'\n' || *b == b'\r') {
            let line_bytes = &rest[..pos];
            if line_bytes.len() > MAX_SSE_LINE_BYTES.saturating_sub(self.buf.len()) {
                return Err(SseError::LineTooLarge);
            }
            let terminator = rest[pos];
            let mut consumed = pos + 1;
            if terminator == b'\r' {
                if rest.get(consumed) == Some(&b'\n') {
                    consumed += 1;
                } else if consumed == rest.len() {
                    // Might be half of a CRLF split across chunks.
                    self.skip_lf = true;
                }
            }
            if self.buf.is_empty() {
                // Fast path: the whole line is inside this chunk (the
                // common case — upstream frames arrive whole), so decode
                // it in place. Decoding is safe here because neither
                // `0x0A` nor `0x0D` can appear as a UTF-8 continuation
                // byte, so every line ends on a character boundary.
                match std::str::from_utf8(line_bytes) {
                    Ok(text) => self.process_line(text, &mut events)?,
                    Err(_) => {
                        let text = String::from_utf8_lossy(line_bytes);
                        self.process_line(&text, &mut events)?;
                    }
                }
            } else {
                self.buf.extend_from_slice(line_bytes);
                let mut raw = std::mem::take(&mut self.buf);
                let line = match std::str::from_utf8(&raw) {
                    Ok(text) => text.to_string(),
                    Err(_) => String::from_utf8_lossy(&raw).into_owned(),
                };
                let result = self.process_line(&line, &mut events);
                // Keep the allocation for the next split line.
                raw.clear();
                self.buf = raw;
                result?;
            }
            rest = &rest[consumed..];
            if terminator == b'\r' && !rest.is_empty() {
                self.skip_lf = false;
            }
        }
        if rest.len() > MAX_SSE_LINE_BYTES.saturating_sub(self.buf.len()) {
            return Err(SseError::LineTooLarge);
        }
        self.buf.extend_from_slice(rest);
        Ok(events)
    }

    fn process_line(&mut self, line: &str, events: &mut Vec<SseEvent>) -> Result<(), SseError> {
        // A UTF-8 BOM before the first field is framing, not content:
        // left in place it hides the first `data:`/`event:` line.
        let line = if self.saw_first_line {
            line
        } else {
            self.saw_first_line = true;
            line.strip_prefix('\u{feff}').unwrap_or(line)
        };
        if line.is_empty() {
            if self.saw_data {
                events.push(SseEvent {
                    event: self.cur_event.take(),
                    data: std::mem::take(&mut self.cur_data),
                });
                self.saw_data = false;
            } else {
                self.cur_event = None;
            }
        } else if let Some(v) = line.strip_prefix("data:") {
            let v = v.strip_prefix(' ').unwrap_or(v);
            // Join on `saw_data`, not on non-empty data: an empty first
            // `data:` line still contributes its newline separator.
            let added = v.len() + usize::from(self.saw_data);
            if added > MAX_SSE_EVENT_BYTES.saturating_sub(self.cur_data.len()) {
                return Err(SseError::EventTooLarge);
            }
            if self.saw_data {
                self.cur_data.push('\n');
            }
            self.cur_data.push_str(v);
            self.saw_data = true;
        } else if let Some(v) = line.strip_prefix("event:") {
            let v = v.strip_prefix(' ').unwrap_or(v);
            if v.len() > MAX_SSE_EVENT_BYTES {
                return Err(SseError::EventTooLarge);
            }
            self.cur_event = Some(v.to_string());
        }
        // `id:` and comment lines (`: ...`) are ignored
        Ok(())
    }

    /// Flush at end of stream. The final event often arrives without
    /// its trailing blank line — sometimes without even the final
    /// newline — when an upstream simply closes after the last chunk.
    /// That event carries the finish reason and usually the usage, so
    /// dropping it truncates the reply and loses the accounting.
    pub fn finish(&mut self) -> Option<SseEvent> {
        self.skip_lf = false;
        if !self.buf.is_empty() {
            let raw = std::mem::take(&mut self.buf);
            let line = match std::str::from_utf8(&raw) {
                Ok(text) => text.to_string(),
                Err(_) => String::from_utf8_lossy(&raw).into_owned(),
            };
            let mut events = Vec::new();
            // Best effort: an oversized tail event is dropped here; the
            // production paths feed a synthetic blank line at EOF so the
            // cap error surfaces through `feed` instead.
            let _ = self.process_line(line.trim_end_matches('\r'), &mut events);
            if let Some(event) = events.into_iter().next() {
                return Some(event);
            }
        }
        if self.saw_data {
            self.saw_data = false;
            Some(SseEvent {
                event: self.cur_event.take(),
                data: std::mem::take(&mut self.cur_data),
            })
        } else {
            self.cur_event = None;
            None
        }
    }
}

/// Serialize one `data:` frame.
pub fn frame_data(payload: &str) -> Bytes {
    // Multi-line payloads need one `data:` line per payload line: a
    // raw newline inside a single data line terminates the event
    // early for compliant parsers.
    let mut out = Vec::with_capacity(payload.len() + 8);
    for line in payload.split('\n') {
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(line.trim_end_matches('\r').as_bytes());
        out.extend_from_slice(b"\n");
    }
    out.extend_from_slice(b"\n");
    Bytes::from(out)
}

/// Serialize an event with an explicit `event:` name (anthropic wire style).
pub fn frame_event(event: &str, payload: &str) -> Bytes {
    let mut out = Vec::with_capacity(event.len() + payload.len() + 16);
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(event.as_bytes());
    out.extend_from_slice(b"\n");
    for line in payload.split('\n') {
        out.extend_from_slice(b"data: ");
        out.extend_from_slice(line.trim_end_matches('\r').as_bytes());
        out.extend_from_slice(b"\n");
    }
    out.extend_from_slice(b"\n");
    Bytes::from(out)
}

/// Serialize a JSON value straight into its `data:` frame. The stream
/// pump emits one frame per upstream chunk; going through
/// `value.to_string()` first allocated the payload twice (the String,
/// then the frame copy) on every token.
pub fn frame_data_json(value: &Value) -> Bytes {
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(b"data: ");
    let _ = serde_json::to_writer(&mut out, value);
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

/// [`frame_data_json`] with an explicit `event:` name.
pub fn frame_event_json(event: &str, value: &Value) -> Bytes {
    let mut out = Vec::with_capacity(event.len() + 256);
    out.extend_from_slice(b"event: ");
    out.extend_from_slice(event.as_bytes());
    out.extend_from_slice(b"\ndata: ");
    let _ = serde_json::to_writer(&mut out, value);
    out.extend_from_slice(b"\n\n");
    Bytes::from(out)
}

/// Serialized length of a JSON value without materialising it (the
/// stream pump's held-frame byte accounting used to allocate the whole
/// string just to measure it).
pub fn json_len(value: &Value) -> usize {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut counter = Counter(0);
    let _ = serde_json::to_writer(&mut counter, value);
    counter.0
}

/// Keepalive comment frame (ignored by SSE clients, resets proxy idle timers).
pub fn frame_keepalive() -> Bytes {
    Bytes::from_static(b": keepalive\n\n")
}

pub const DONE_MARKER: &str = "[DONE]";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_simple_stream() {
        let mut p = SseParser::default();
        let evs = p.feed(b"data: {\"a\":1}\n\ndata: {\"b\":2}\n\n").unwrap();
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].data, "{\"a\":1}");
        assert_eq!(evs[1].data, "{\"b\":2}");
    }

    #[test]
    fn parses_named_events_and_multiline_data() {
        let mut p = SseParser::default();
        let evs = p.feed(b"event: message_start\ndata: {\"x\":\ndata:1}\n\n").unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].event.as_deref(), Some("message_start"));
        assert_eq!(evs[0].data, "{\"x\":\n1}");
    }

    #[test]
    fn handles_chunk_boundaries() {
        let mut p = SseParser::default();
        let e1 = p.feed(b"data: {\"a\":").unwrap();
        assert!(e1.is_empty());
        let e2 = p.feed(b"1}\n\ndata: [DONE]\n\n").unwrap();
        assert_eq!(e2.len(), 2);
        assert_eq!(e2[0].data, "{\"a\":1}");
        assert_eq!(e2[1].data, "[DONE]");
    }

    #[test]
    fn comments_and_ids_ignored() {
        let mut p = SseParser::default();
        let evs = p.feed(b": keepalive\nid: 1\ndata: hi\n\n").unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data, "hi");
        assert_eq!(evs[0].event, None);
    }

    #[test]
    fn crlf_line_endings() {
        let mut p = SseParser::default();
        let evs = p.feed(b"data: ok\r\n\r\n").unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data, "ok");
    }


    #[test]
    fn an_oversized_line_is_an_error_not_unbounded_buffering() {
        let mut p = SseParser::default();
        // No newline at all: the partial line alone crosses the cap.
        let chunk = vec![b'x'; MAX_SSE_LINE_BYTES + 1];
        assert_eq!(p.feed(&chunk), Err(SseError::LineTooLarge));
        // Split across chunks, the accumulation is still capped.
        let mut p = SseParser::default();
        let half = vec![b'x'; MAX_SSE_LINE_BYTES / 2 + 1];
        assert!(p.feed(&half).is_ok());
        assert_eq!(p.feed(&half), Err(SseError::LineTooLarge));
    }

    #[test]
    fn an_oversized_multiline_event_is_an_error() {
        // Each line is under the line cap; together they cross the event cap.
        let line = format!("data: {}\n", "x".repeat(MAX_SSE_EVENT_BYTES / 2 - 10));
        let mut p = SseParser::default();
        assert!(p.feed(line.as_bytes()).is_ok());
        assert!(p.feed(line.as_bytes()).is_ok());
        assert_eq!(p.feed(line.as_bytes()), Err(SseError::EventTooLarge));
    }

    #[test]
    fn one_chunk_of_many_small_events_is_not_capped_as_a_whole() {
        let mut payload = String::new();
        for i in 0..10_000 {
            payload.push_str(&format!("data: {{\"i\":{i}}}\n\n"));
        }
        assert!(payload.len() > 100_000);
        let mut p = SseParser::default();
        let evs = p.feed(payload.as_bytes()).unwrap();
        assert_eq!(evs.len(), 10_000);
    }


    #[test]
    fn cr_only_and_mixed_line_endings() {
        let mut p = SseParser::default();
        let evs = p.feed(b"event: ping\rdata: {\"a\":1}\r\rdata: [DONE]\r\r").unwrap();
        assert_eq!(evs.len(), 2, "{evs:?}");
        assert_eq!(evs[0].event.as_deref(), Some("ping"));
        assert_eq!(evs[0].data, "{\"a\":1}");
        assert_eq!(evs[1].data, "[DONE]");

        // CRLF split across chunks is one terminator, not a blank line:
        // the multi-line event must not dispatch after its first line.
        let mut p = SseParser::default();
        assert!(p.feed(b"data: {\"x\":\r").unwrap().is_empty());
        let evs = p.feed(b"\ndata: 1}\r\n\r\n").unwrap();
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert_eq!(evs[0].data, "{\"x\":\n1}");
    }

    #[test]
    fn a_leading_bom_does_not_hide_the_first_event() {
        let mut p = SseParser::default();
        let evs = p.feed("\u{feff}data: {\"a\":1}\n\n".as_bytes()).unwrap();
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].data, "{\"a\":1}");
    }

    #[test]
    fn finish_flushes_an_event_without_its_trailing_blank_line() {
        // No blank line, and no final newline either: the usage/finish
        // chunk an upstream sends right before closing.
        let mut p = SseParser::default();
        assert!(p.feed(b"data: {\"a\":1}").unwrap().is_empty());
        assert_eq!(p.finish().unwrap().data, "{\"a\":1}");
        assert!(p.finish().is_none());

        // Newline-terminated but never blank-line dispatched.
        let mut p = SseParser::default();
        assert!(p.feed(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n").unwrap().is_empty());
        let ev = p.finish().unwrap();
        assert_eq!(ev.event.as_deref(), Some("message_stop"));

        // An empty data payload is still an event.
        let mut p = SseParser::default();
        assert!(p.feed(b"data:\n").unwrap().is_empty());
        assert_eq!(p.finish().unwrap().data, "");
    }

    #[test]
    fn json_frames_match_the_string_frames_byte_for_byte() {
        let value = serde_json::json!({"choices": [{"delta": {"content": "héllo \"x\""}}], "n": 3});
        assert_eq!(frame_data_json(&value), frame_data(&value.to_string()));
        assert_eq!(
            frame_event_json("content_block_delta", &value),
            frame_event("content_block_delta", &value.to_string())
        );
        assert_eq!(json_len(&value), value.to_string().len());
        assert_eq!(json_len(&serde_json::json!(null)), 4);
    }

    #[test]
    fn keepalive_frame_shape() {
        assert_eq!(frame_keepalive(), Bytes::from(": keepalive\n\n"));
        assert_eq!(frame_data("[DONE]"), Bytes::from("data: [DONE]\n\n"));
        assert_eq!(
            frame_event("ping", "{}"),
            Bytes::from("event: ping\ndata: {}\n\n")
        );
    }
}

#[cfg(test)]
mod cross_chunk_utf8_tests {
    use super::*;

    /// A multi-byte character split across two upstream chunks must survive:
    /// decoding each chunk lossily would write U+FFFD into the middle of the
    /// payload (every CJK line that crossed a chunk boundary was affected).
    #[test]
    fn a_character_split_across_chunks_survives() {
        let payload = format!("data: {}\n\n", "汉".repeat(40));
        let bytes = payload.as_bytes();
        // "data: " is 6 bytes; the next 3 bytes are the first 汉 — split one
        // byte into it so the boundary lands inside a character.
        let (first, second) = bytes.split_at(7);
        assert!(
            std::str::from_utf8(second).is_err(),
            "the split must land inside a multi-byte sequence for this probe"
        );

        let mut parser = SseParser::default();
        let mut events = parser.feed(first).unwrap();
        events.extend(parser.feed(second).unwrap());
        if let Some(done) = parser.finish() {
            events.push(done);
        }

        assert_eq!(events.len(), 1, "one event expected, got {:?}", events);
        let data = &events[0].data;
        assert!(!data.contains('\u{FFFD}'), "the payload was corrupted: {data:?}");
        assert!(data.contains(&"汉".repeat(40)), "payload incomplete: {data:?}");
    }

    /// The common case still works: whole chunks decode as before.
    #[test]
    fn whole_chunks_decode_normally() {
        let mut parser = SseParser::default();
        let mut events = parser.feed("data: {\"a\":1}\n\n".as_bytes()).unwrap();
        if let Some(done) = parser.finish() {
            events.push(done);
        }
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].data, "{\"a\":1}");
    }

    #[test]
    fn roxy3_frame_data_splits_multiline_payload() {
        let frame = frame_data("line1\nline2");
        assert_eq!(&frame[..], b"data: line1\ndata: line2\n\n");
        // Round-trip through the parser.
        let mut p = SseParser::default();
        let evs = p.feed(&frame).unwrap();
        assert_eq!(evs[0].data, "line1\nline2");
    }

    #[test]
    fn roxy3_bom_only_stripped_on_first_line() {
        let mut p = SseParser::default();
        let evs = p
            .feed("\u{feff}data: a\n\ndata: \u{feff}b\n\n".as_bytes())
            .unwrap();
        assert_eq!(evs[0].data, "a");
        assert_eq!(evs[1].data, "\u{feff}b");
    }
}
