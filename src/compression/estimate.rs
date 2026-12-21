//! Token estimation (parity: `open-sse/services/compression/stats.ts`).
//!
//! The estimates are defined over the *serialized* body (compact JSON, then
//! a chars-per-token heuristic), but nothing here materialises that string:
//! a walker counts exactly what `serde_json::to_string` would emit —
//! quotes, escapes, punctuation, number spellings — without allocating.
//! Serializing an 82KB body just to count it cost ~111us, and the official
//! estimate additionally deep-cloned the body to strip binary payloads
//! (~3x that). The walker is byte-identical by construction and pinned by
//! the equivalence tests below.

use serde_json::Value;

/// Counters over a serialized JSON text, gathered in one walk.
#[derive(Default)]
struct Counts {
    /// UTF-16 code units (JavaScript `String.length`).
    utf16: i64,
    /// ASCII characters.
    ascii: i64,
    /// ASCII punctuation/symbol characters (subset of `ascii`): code
    /// and JSON tokenize far denser than prose.
    punct: i64,
    /// Non-ASCII characters (one per Unicode scalar, astral included).
    wide: i64,
}

impl Counts {
    /// Serialized punctuation / literal text: pure ASCII, one unit each.
    fn ascii_text(&mut self, n: i64) {
        self.utf16 += n;
        self.ascii += n;
        // Structural JSON / escapes: punctuation-dense by construction.
        self.punct += n;
    }

    fn ascii_prose(&mut self, n: i64) {
        self.utf16 += n;
        self.ascii += n;
    }

    fn ascii_mixed(&mut self, n: i64, punct: i64) {
        self.utf16 += n;
        self.ascii += n;
        self.punct += punct;
    }

    /// One JSON string literal, quotes included, with serde_json's escape
    /// rules: `\"`, `\\`, `\b`, `\f`, `\n`, `\r`, `\t`, other control
    /// characters as `\u00XX`; everything else passes through unescaped.
    fn string(&mut self, text: &str) {
        self.ascii_text(2); // quotes
        let bytes = text.as_bytes();
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            // SWAR fast path: a word of plain printable ASCII with no
            // quote/backslash needs no per-byte work. Most message and
            // tool-schema text is exactly that; a naive byte loop lost to
            // serde_json's own scanner and made the walker slower than
            // serializing.
            let word = u64::from_le_bytes(chunk.try_into().unwrap());
            if !word_has_special(word) {
                // Punctuation inside the word still counts denser.
                let punct = chunk
                    .iter()
                    .filter(|b| b.is_ascii_punctuation())
                    .count() as i64;
                self.ascii_prose(8);
                self.punct += punct;
                continue;
            }
            for &byte in chunk {
                self.string_byte(byte);
            }
        }
        for &byte in chunks.remainder() {
            self.string_byte(byte);
        }
    }

    fn string_byte(&mut self, byte: u8) {
        match byte {
            b'"' | b'\\' => self.ascii_text(2),
            0x08 | 0x0C | b'\n' | b'\r' | b'\t' => self.ascii_mixed(2, 1),
            0x00..=0x1F => self.ascii_mixed(6, 1),
            0x20..=0x7F => {
                self.ascii_prose(1);
                if byte.is_ascii_punctuation() {
                    self.punct += 1;
                }
            }
            // UTF-8 lead bytes: one wide character each; a 4-byte lead
            // is an astral character, two UTF-16 units. Continuation
            // bytes (0x80..=0xBF) count nothing.
            0xC0..=0xEF => {
                self.utf16 += 1;
                self.wide += 1;
            }
            0xF0..=0xFF => {
                self.utf16 += 2;
                self.wide += 1;
            }
            _ => {}
        }
    }

    fn number(&mut self, number: &serde_json::Number) {
        // Integers: digit count arithmetically. Floats: serde_json spells
        // them with ryu (via `Display`); count that spelling through a
        // stack writer instead of allocating a String per number.
        if let Some(v) = number.as_u64().or_else(|| number.as_i64().map(i64::unsigned_abs)) {
            let mut digits = 1i64;
            let mut rest = v / 10;
            while rest > 0 {
                digits += 1;
                rest /= 10;
            }
            let negative = number.as_i64().is_some_and(|v| v < 0);
            self.ascii_mixed(digits + i64::from(negative), i64::from(negative));
        } else {
            use std::fmt::Write as _;
            struct Counter(i64, i64);
            impl std::fmt::Write for Counter {
                fn write_str(&mut self, s: &str) -> std::fmt::Result {
                    self.0 += s.len() as i64;
                    self.1 += s.bytes().filter(|b| b.is_ascii_punctuation()).count() as i64;
                    Ok(())
                }
            }
            let mut counter = Counter(0, 0);
            let _ = write!(counter, "{number}");
            self.ascii_mixed(counter.0, counter.1);
        }
    }

    /// Walk `value` as compact JSON. With `strip_binary`, embedded binary
    /// payloads are counted as the `"<binary>"` placeholder and tallied in
    /// `images` instead of being walked (the official estimate's rule).
    fn value(&mut self, value: &Value, strip_binary: bool, images: &mut i64) {
        match value {
            Value::Null => self.ascii_prose(4),
            Value::Bool(true) => self.ascii_prose(4),
            Value::Bool(false) => self.ascii_prose(5),
            Value::Number(number) => self.number(number),
            Value::String(text) => self.string(text),
            Value::Array(items) => {
                self.ascii_text(2 + items.len().saturating_sub(1) as i64);
                for item in items {
                    self.value(item, strip_binary, images);
                }
            }
            Value::Object(map) => {
                self.ascii_text(2 + map.len().saturating_sub(1) as i64);
                for (key, item) in map {
                    self.string(key);
                    self.ascii_text(1); // ':'
                    // These keys hold media in every wire format the gateway
                    // accepts: a data URL, a fetched image, a base64 file.
                    // Prose never lives there, so charging the encoded
                    // length as text is what made an image-bearing request
                    // look a hundred times its real size.
                    let binary = strip_binary
                        && matches!(
                            key.as_str(),
                            "url"
                                | "data"
                                | "file_data"
                                | "file_data_url"
                                | "image_url"
                                | "b64_json"
                                | "base64"
                        )
                        && item.as_str().is_some_and(is_binary_payload);
                    if binary {
                        *images += 1;
                        self.string("<binary>");
                    } else {
                        self.value(item, strip_binary, images);
                    }
                }
            }
        }
    }
}

/// A value is binary only when it actually looks like encoded media:
/// a `data:...;base64,` URI or a long pure-base64 string. The old rule
/// (any long string under url/data) charged 200k of prose as one
/// 1600-token image and routed it to a tiny model.
fn is_binary_payload(s: &str) -> bool {
    if let Some(rest) = s.strip_prefix("data:") {
        return rest.contains(";base64,");
    }
    s.len() > 1024
        && s.len() % 4 == 0
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
}

/// SWAR check: does this word contain a byte that is non-ASCII, a control
/// character, a quote or a backslash — anything `string` must count
/// individually?
fn word_has_special(word: u64) -> bool {
    const HI: u64 = 0x8080_8080_8080_8080;
    const LO: u64 = 0x0101_0101_0101_0101;
    // Non-ASCII byte present.
    if word & HI != 0 {
        return true;
    }
    // Byte < 0x20: (word - 0x20..) borrows into the high bit exactly for
    // bytes below 0x20 (given no high bits are set, checked above).
    if word.wrapping_sub(0x2020_2020_2020_2020) & HI != 0 {
        return true;
    }
    // Byte equal to '"' or '\\': haszero(word ^ broadcast).
    for needle in [b'"', b'\\'] {
        let x = word ^ (LO * u64::from(needle));
        if x.wrapping_sub(LO) & !x & HI != 0 {
            return true;
        }
    }
    false
}

/// Estimate a string the same way JavaScript's `Math.ceil(text.length / 4)`
/// does. `text.length` counts UTF-16 code units, not Unicode scalar values.
pub fn estimate_tokens(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    // UTF-16 units from UTF-8 bytes: every lead byte is one unit, a 4-byte
    // lead (astral character) is a surrogate pair, continuations are none.
    let mut units: i64 = 0;
    let bytes = text.as_bytes();
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        if word & 0x8080_8080_8080_8080 == 0 {
            units += 8;
            continue;
        }
        for &byte in chunk {
            if byte < 0x80 || byte >= 0xC0 {
                units += 1;
                if byte >= 0xF0 {
                    units += 1;
                }
            }
        }
    }
    for &byte in chunks.remainder() {
        if byte < 0x80 || byte >= 0xC0 {
            units += 1;
            if byte >= 0xF0 {
                units += 1;
            }
        }
    }
    (units + 3) / 4
}

/// Estimate a structured request as compact JSON followed by the same
/// character heuristic used by the original compression stats.
pub fn estimate_value_tokens(value: &Value) -> i64 {
    if value.is_null() {
        return 0;
    }
    let mut counts = Counts::default();
    counts.value(value, false, &mut 0);
    (counts.utf16 + 3) / 4
}

/// Conservative estimate: English prose about 0.3 token/char, code/JSON
/// punctuation about 0.7, CJK/emoji about 1.
///
/// The ratios are the vendor's own, so this is the estimate to judge a request
/// against a DeepSeek model's window with. Counting UTF-16 code units per four
/// undercounts CJK by more than half, which let requests that cannot fit pass
/// the fit test.
pub fn estimate_tokens_official(text: &str) -> i64 {
    let mut ascii: i64 = 0;
    let mut punct: i64 = 0;
    let mut wide: i64 = 0;
    let bytes = text.as_bytes();
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        if word & 0x8080_8080_8080_8080 == 0 {
            ascii += 8;
            punct += chunk.iter().filter(|b| b.is_ascii_punctuation()).count() as i64;
            continue;
        }
        for &byte in chunk {
            if byte < 0x80 {
                ascii += 1;
                if byte.is_ascii_punctuation() {
                    punct += 1;
                }
            } else if byte >= 0xC0 {
                wide += 1;
            }
        }
    }
    for &byte in chunks.remainder() {
        if byte < 0x80 {
            ascii += 1;
            if byte.is_ascii_punctuation() {
                punct += 1;
            }
        } else if byte >= 0xC0 {
            wide += 1;
        }
    }
    conservative_tokens(ascii, punct, wide)
}

/// Conservative context-fit estimate. Prose ~0.3 token/char, but code
/// and JSON punctuation tokenizes at roughly double that, and CJK /
/// emoji run ~1 token per character on common tokenizers (the old
/// 0.6 undercounted fit by 1.3-4x on code/JSON/CJK/emoji).
fn conservative_tokens(ascii: i64, punct: i64, wide: i64) -> i64 {
    let prose = (ascii - punct).max(0);
    (prose * 3 + 9) / 10 + (punct * 7 + 9) / 10 + wide
}

/// What one embedded binary payload costs: the upstream bills an image by its
/// pixels, never by the length of its base64 text.
pub const IMAGE_TOKEN_COST: i64 = 1600;

/// Estimate a request body with the official ratios, charging embedded binary
/// payloads per item instead of per encoded character.
///
/// A base64 image is thousands of characters of text but a few dozen tokens of
/// input, so counting its length inflates any request carrying one by two
/// orders of magnitude and prunes candidates that would have served it.
pub fn estimate_value_tokens_official(value: &Value) -> i64 {
    if value.is_null() {
        return 0;
    }
    let mut counts = Counts::default();
    let mut images: i64 = 0;
    counts.value(value, true, &mut images);
    conservative_tokens(counts.ascii, counts.punct, counts.wide) + images * IMAGE_TOKEN_COST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chars_per_four() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("ab"), 1);
        assert_eq!(estimate_tokens("abcdefgh"), 2); // 8/4
        assert_eq!(estimate_tokens("abcdefghi"), 3); // 9/4 → ceil 3
    }

    #[test]
    fn structured_values_include_json_shape() {
        let value = serde_json::json!({"messages": [{"role": "user", "content": "hello"}]});
        assert_eq!(estimate_value_tokens(&value), estimate_tokens(&serde_json::to_string(&value).unwrap()));
        assert!(estimate_value_tokens(&value) > estimate_tokens("hello"));
    }

    #[test]
    fn unicode_uses_utf16_code_units() {
        assert_eq!(estimate_tokens("😀😀"), 1);
    }

    #[test]
    fn official_estimate_matches_deepseek_ratios() {
        assert_eq!(estimate_tokens_official(""), 0);
        // 0.3 per English prose character, 1 per Chinese one.
        assert_eq!(estimate_tokens_official(&"a".repeat(100)), 30);
        assert_eq!(estimate_tokens_official(&"汉".repeat(100)), 100);
        // A ratio that is not a whole number rounds up, never down.
        assert_eq!(estimate_tokens_official("a"), 1);
        assert_eq!(estimate_tokens_official("汉"), 1);
    }

    #[test]
    fn binary_payloads_are_counted_per_item() {
        // `images` payloads of `n` base64 characters each, beside fixed text.
        let body = |images: usize, n: usize| {
            let mut content = vec![serde_json::json!({"type": "text", "text": "what is this?"})];
            for _ in 0..images {
                content.push(serde_json::json!({
                    "type": "image_url",
                    "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(n))},
                }));
            }
            serde_json::json!({"messages": [{"role": "user", "content": content}]})
        };
        assert_eq!(
            estimate_value_tokens_official(&body(1, 1_000)),
            estimate_value_tokens_official(&body(1, 50_000)),
            "the encoded length must not reach the estimate"
        );
        // One image costs its constant plus the few tokens of its own JSON
        // shape, never a share of its base64 text.
        let one = estimate_value_tokens_official(&body(1, 50_000))
            - estimate_value_tokens_official(&body(0, 0));
        assert!(
            (IMAGE_TOKEN_COST..IMAGE_TOKEN_COST + 100).contains(&one),
            "one image cost {one}"
        );
    }

    /// The walker must agree with actually serializing, on every shape the
    /// serializer spells specially: escapes, control characters, astral
    /// planes, float spellings, empty containers, binary payloads.
    #[test]
    fn walker_matches_serialization() {
        let values = vec![
            serde_json::json!(null),
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(i64::MIN),
            serde_json::json!(u64::MAX),
            serde_json::json!(0.1),
            serde_json::json!(-2.5e-10),
            serde_json::json!(1e100),
            serde_json::json!(""),
            serde_json::json!("quote \" backslash \\ slash / del \u{7f}"),
            serde_json::json!("controls \u{0}\u{1}\u{8}\u{c}\n\r\t\u{1f}"),
            serde_json::json!("汉😀é"),
            serde_json::json!([]),
            serde_json::json!({}),
            serde_json::json!({"a": [1, "two", {"b": null}], "": {"nested": [[]]}}),
            serde_json::json!({"messages": [{"role": "user", "content": "hello 汉 😀 \"x\"\n"}],
                               "temperature": 0.7, "max_tokens": 4096}),
            // Long strings exercise the SWAR fast path, with specials at
            // word boundaries and in the remainder.
            serde_json::json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            serde_json::json!("aaaaaaa\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            serde_json::json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\aaaaaaa"),
            serde_json::json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\u{1}aaaaaaa"),
            serde_json::json!("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa汉aaaaaaa😀"),
            serde_json::json!("1234567\n12345678\t123456789"),
        ];
        for value in &values {
            let serialized = serde_json::to_string(value).unwrap();
            if !value.is_null() {
                assert_eq!(
                    estimate_value_tokens(value),
                    estimate_tokens(&serialized),
                    "value {value}"
                );
                assert_eq!(
                    estimate_value_tokens_official(value),
                    estimate_tokens_official(&serialized),
                    "official value {value}"
                );
            }
        }
        // Binary payload: placeholder spelling, not the payload.
        let with_image = serde_json::json!({"url": format!("data:image/png;base64,{}", "A".repeat(5000))});
        let stripped = serde_json::json!({"url": "<binary>"});
        assert_eq!(
            estimate_value_tokens_official(&with_image),
            estimate_tokens_official(&serde_json::to_string(&stripped).unwrap())
                + IMAGE_TOKEN_COST
        );
    }

    #[test]
    fn roxy1_estimate_prose_under_data_is_not_binary() {
        let prose = "the quick brown fox jumps over the lazy dog ".repeat(200);
        let v = serde_json::json!({"messages": [{"role": "user", "content": [
            {"type": "text", "data": prose}]}]});
        let est = estimate_value_tokens_official(&v);
        assert!(est > 2000, "9k prose chars must not charge as one image: {est}");
        let img = serde_json::json!({"messages": [{"role": "user", "content": [
            {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", "QUJD".repeat(1000))}}]}]});
        let est = estimate_value_tokens_official(&img);
        assert!(est < IMAGE_TOKEN_COST + 100, "image flat charge: {est}");
    }

    #[test]
    fn roxy1_estimate_cjk_and_code_density() {
        assert_eq!(estimate_tokens_official(&"漢".repeat(100)), 100);
        let code = estimate_tokens_official("{\"a\":[1,2,{\"b\":\"c\"}],\"d\":true}");
        let prose = estimate_tokens_official("the quick brown fox jumps over it");
        assert!(code > prose, "code {code} vs prose {prose}");
    }

}
