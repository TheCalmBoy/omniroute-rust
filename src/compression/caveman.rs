//! Caveman compression engine (parity: `open-sse/services/compression/caveman.ts`
//! + `cavemanRules.ts`).
//!
//! Rule-based phrase compression (lite intensity only; full/ultra were
//! removed in the 2026-12-18 audit), per-role rule contexts, preserved-block tombstoning,
//! artifact cleanup and sentence recapitalization.

use crate::compression::estimate::estimate_tokens;
use crate::compression::preserve::{
    extract_preserved_blocks, has_protected_structure, restore_preserved_blocks,
};
use fancy_regex::Regex;
use once_cell::sync::Lazy;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Intensity {
    /// Only lite survives the 2026-12-18 audit: full/ultra removed
    /// hedging/contrast and flipped meaning (89.5%/84.2% canary on the
    /// rich corpus vs 100% for lite). Legacy names parse to Lite.
    Lite,
}

impl Intensity {
    pub fn parse(s: &str) -> Self {
        match s {
            _ => Intensity::Lite,
        }
    }
    pub fn rank(self) -> i32 {
        match self {
            Intensity::Lite => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctx {
    All,
    User,
    Assistant,
}

/// Replacement semantics (parity: static "" / lookup-map / keep original).
#[derive(Debug, Clone, Copy)]
pub enum Action {
    /// drop the match
    Remove,
    /// replace with a fixed string
    Static(&'static str),
    /// lookup by lowercased trimmed match; keep the original when missing
    Map(&'static [(&'static str, &'static str)]),
}

#[derive(Debug, Clone)]
pub struct Rule {
    pub name: &'static str,
    pub pattern: &'static str,
    pub anchored_line: bool,
    pub action: Action,
    pub context: Ctx,
    pub min_intensity: Intensity,
}

use Ctx::{All, Assistant, User};
use Intensity::Lite as ILite;

/// The full rule table (parity: `CAVEMAN_RULES`, 34 rules). Patterns mirror the
/// original regex sources; maps mirror the original lookup functions.
pub static RULES: &[Rule] = &[
    // ── Category 1: Filler removal ────────────────────────────────────────
    rule_plain("pleasantries",
        r"\b(i'?d be happy to|i would be happy to|i'?d be glad to|i would be glad to|glad to help|happy to|thank you|thanks|you'?re welcome)\b[,.!?\s]*",
        Action::Remove, All, ILite),
    rule_plain("polite_framing",
        r"\b(please|kindly|could you please|would you please|can you please|i would like you to|i want you to|i need you to)\b\s*",
        Action::Remove, All, ILite),
    rule_all_map("verbose_instructions",
        r"\b(provide a detailed explanation of|give me a comprehensive explanation of|write an in-depth explanation of|create a thorough explanation of|provide a detailed|give me a comprehensive|write an in-depth|create a thorough|explain in detail)\b",
        &[("provide a detailed explanation of", "explain "), ("give me a comprehensive explanation of", "explain "), ("write an in-depth explanation of", "explain "), ("create a thorough explanation of", "explain "), ("provide a detailed", "provide "), ("give me a comprehensive", "give "), ("write an in-depth", "write "), ("create a thorough", "create "), ("explain in detail", "explain ")],
        All, ILite),
    rule_plain("filler_adverbs",
        r"(?<![a-z])\b(basically|essentially|actually|literally|simply|currently)\b\s*",
        Action::Remove, All, ILite),
    rule_anchored("filler_phrases",
        r"^(i want to|i need to|i'?d like to|i'?m looking for)\b\s*",
        Action::Remove, User, ILite),
    rule_anchored("redundant_openers",
        r"^(hi there|hello|good morning|hey)\s*[,.!?\s]?\s*",
        Action::Remove, User, ILite),
    rule_plain("verbose_requests",
        r"\b(i was wondering if you could|would it be possible to)\b\s*",
        Action::Remove, User, ILite),
    rule_anchored("self_reference",
        r"^(i am trying to|i am working on|i have been)\b\s*",
        Action::Remove, User, ILite),
    rule_plain("excessive_gratitude",
        r"\b(thank you so much|thanks in advance|i really appreciate)\b[,.!?\s]*",
        Action::Remove, All, ILite),
    // ── Category 2: Context condensation ──────────────────────────────────
    rule_all_map("explanatory_prefix",
        r"\b(the function appears to be handling|the code seems to|the class is|this module is)\b",
        &[("the function appears to be handling", "Function:"), ("the code seems to", "Code:"), ("the class is", "Class:"), ("this module is", "Module:")],
        All, ILite),
    rule_plain("question_to_directive",
        r"\b(can you explain why|could you show me how|would you tell me|can you tell me)\b\s*",
        Action::Map(&[("can you explain why", "Explain why "), ("could you show me how", "Show how "), ("would you tell me", "Tell me "), ("can you tell me", "Tell me ")]),
        User, ILite),
    rule_static("context_setup",
        r"\b(i have the following code|here is my code|below is the code)\b\s*[:.]?\s*",
        "Code:", User, ILite),
    rule_static("intent_clarification",
        r"\b(what i'?m trying to do is|my objective is to|what i need is|i'?m aiming to)\b\s*",
        "Goal:", User, ILite),
    rule_plain("background_removal",
        r"\b(as you may know,?\s*|as we discussed earlier,?\s*)",
        Action::Remove, All, ILite),
    rule_anchored("meta_commentary",
        r"^(note that|keep in mind that|remember that)\b\s*",
        Action::Remove, All, ILite),
    rule_all_map("purpose_statement",
        r"\b(for the purpose of|with the goal of|in an effort to|for every)\b",
        &[("for the purpose of", "for"), ("with the goal of", "to"), ("in an effort to", "to"), ("for every", "per")],
        All, ILite),
    // ── Category 3: Structural compression ────────────────────────────────
    rule_static("purpose_phrases",
        r"\b(in order to|so as to)\b\s*",
        "to ", All, ILite),
    rule_static("verbose_connectors",
        r"\b(furthermore|additionally|moreover|in addition)\b\s*",
        "also ", All, ILite),
    rule_plain("emphasis_removal",
        r"\b(very|really|extremely|highly|quite)\s+(?=[a-z])",
        Action::Remove, All, ILite),
    // ── Category 4: Multi-turn dedup ───────────────────────────────────────
    rule_static("repeated_context",
        r"\b(as we discussed earlier|as mentioned before|as previously stated|as i said before)\b[,.]?\s*",
        "See above. ", All, ILite),
    rule_static("repeated_question",
        r"\b(same question as before|i asked this earlier|this is the same question)\b[,.]?\s*",
        "[same question] ", User, ILite),
    rule_static("reestablished_context",
        r"\b(going back to the code above|referring back to|returning to)\b\s*",
        "Re: ", All, ILite),
    rule_static("summary_replacement",
        r"\b(to summarize what we'?ve discussed|in summary of our conversation|to recap)\b[,.]?\s*",
        "Summary: ", Assistant, ILite),
];

const fn rule_plain(name: &'static str, pattern: &'static str, action: Action, context: Ctx, min_intensity: Intensity) -> Rule {
    Rule { name, pattern, anchored_line: false, action, context, min_intensity }
}

const fn rule_anchored(name: &'static str, pattern: &'static str, action: Action, context: Ctx, min_intensity: Intensity) -> Rule {
    Rule { name, pattern, anchored_line: true, action, context, min_intensity }
}

const fn rule_static(name: &'static str, pattern: &'static str, replacement: &'static str, context: Ctx, min_intensity: Intensity) -> Rule {
    Rule { name, pattern, anchored_line: false, action: Action::Static(replacement), context, min_intensity }
}

const fn rule_all_map(name: &'static str, pattern: &'static str, pairs: &'static [(&'static str, &'static str)], context: Ctx, min_intensity: Intensity) -> Rule {
    Rule { name, pattern, anchored_line: false, action: Action::Map(pairs), context, min_intensity }
}

/// Compiled rules, index-aligned with [`RULES`] (`None` = pattern failed to
/// compile and the rule is skipped, as before). Compiling fancy-regex
/// patterns costs milliseconds each, so this happens once per process —
/// never per message.
static COMPILED: Lazy<Vec<Option<Regex>>> = Lazy::new(|| {
    RULES
        .iter()
        .map(|r| {
            let flags = if r.anchored_line { "(?im)" } else { "(?i)" };
            Regex::new(&format!("{}{}", flags, r.pattern)).ok()
        })
        .collect()
});

/// Keyword prefilter (parity: `shouldAttemptRule`).
fn rule_keywords(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "redundant_phrasing" => &["make sure", "be sure", "due to the fact", "the reason is", "it is important", "you should", "remember to"],
        "pleasantries" => &["sure", "certainly", "of course", "happy to", "thanks", "thank you", "glad to help", "glad to", "no problem", "welcome", "absolutely"],
        "polite_framing" => &["please", "kindly", "could you please", "would you please", "can you please", "i would like you", "i want you", "i need you"],
        "hedging" => &["it seems like", "it appears that", "i think that", "i believe that", "probably", "possibly", "maybe it"],
        "verbose_instructions" => &["provide a detailed", "give me a comprehensive", "write an in-depth", "create a thorough", "explain in detail"],
        "filler_adverbs" => &["basically", "essentially", "actually", "literally", "simply", "currently"],
        "redundant_openers" => &["hi there", "hello", "good morning", "hey"],
        "verbose_requests" => &["i was wondering", "would it be possible"],
        "leader_phrases" => &["i'll", "i will", "i can", "i'd", "let me", "you can", "we will", "we can", "let's"],
        "self_reference" => &["i am trying to", "i am working on", "i have been"],
        "excessive_gratitude" => &["thank you so much", "thanks in advance", "i really appreciate"],
        "qualifier_removal" => &["a bit", "a little", "somewhat", "kind of", "sort of"],
        "compound_collapse" => &["and any potential"],
        "explanatory_prefix" => &["the function appears to be handling", "the code seems to", "the class is", "this module is"],
        "question_to_directive" => &["can you explain why", "could you show me how", "would you tell me", "can you tell me"],
        "context_setup" => &["i have the following code", "here is my code", "below is the code"],
        "intent_clarification" => &["what i'm trying to do", "my objective is to", "what i need is", "i'm aiming to"],
        "background_removal" => &["as you may know", "as we discussed earlier"],
        "meta_commentary" => &["note that", "keep in mind", "remember that"],
        "purpose_statement" => &["for the purpose of", "with the goal of", "in an effort to", "for every"],
        "list_conjunction" => &["and also", "as well as"],
        "purpose_phrases" => &["in order to", "so as to"],
        "redundant_quantifiers" => &["each and every", "any and all"],
        "verbose_connectors" => &["furthermore", "additionally", "moreover", "in addition"],
        "transition_removal" => &["on the other hand", "in contrast", "however"],
        "emphasis_removal" => &["very", "really", "extremely", "highly", "quite"],
        "passive_voice" => &["is being used", "is being called", "is being generated", "was created", "was generated", "was implemented"],
        "repeated_context" => &["as we discussed earlier", "as mentioned before", "as previously stated", "as i said before"],
        "repeated_question" => &["same question as before", "i asked this earlier", "this is the same question"],
        "reestablished_context" => &["going back to the code above", "referring back to", "returning to"],
        "summary_replacement" => &["to summarize", "in summary of our conversation", "to recap"],
        "ultra_abbreviations" => &["database", "configuration", "function", "request", "response", "implementation", "authentication", "authorization", "application", "dependency"],
        "articles" => &[" a ", " an ", " the "],
        "filler_phrases" => &["i want to", "i need to", "i'd like to", "i'm looking for"],
        _ => return None,
    })
}

/// `padded_lower` is the lowercased text wrapped in spaces, built once per
/// message by the caller — rebuilding it per rule copied the whole message
/// ~30 times.
fn should_attempt_rule(name: &str, padded_lower: &str) -> bool {
    match rule_keywords(name) {
        None => true,
        Some(kws) => kws.iter().any(|k| padded_lower.contains(k)),
    }
}

/// Apply one rule with replacement semantics (parity: `applyRulesToText`).
///
/// Returns `None` when the rule changed nothing, so the caller keeps its
/// existing buffer instead of paying a full copy of the message per rule
/// (most rules do not fire on most messages).
fn apply_one_rule(text: &str, re: &Regex, rule: &Rule) -> Option<String> {
    let mut out: Option<String> = None;
    let mut last = 0usize;
    while let Ok(Some(m)) = re.find_from_pos(text, last) {
        let (s, e) = (m.start(), m.end());
        let matched = &text[s..e];
        let replacement: &str = match rule.action {
            Action::Remove => "",
            Action::Static(s) => s,
            Action::Map(pairs) => {
                let key = matched.trim().to_lowercase();
                pairs
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| *v)
                    .unwrap_or(matched)
            }
        };
        if replacement != matched && out.is_none() {
            // First real change: materialise everything up to here verbatim.
            // Earlier matches replaced themselves with themselves, so the
            // original prefix is already correct.
            let mut buf = String::with_capacity(text.len());
            buf.push_str(&text[..s]);
            out = Some(buf);
            last = s;
        }
        if let Some(buf) = out.as_mut() {
            if s > last {
                buf.push_str(&text[last..s]);
            }
            buf.push_str(replacement);
            last = e;
        }
        if e == s {
            break;
        }
        if out.is_none() {
            last = e;
        }
    }
    out.map(|mut buf| {
        buf.push_str(&text[last.min(text.len())..]);
        buf
    })
}

/// Artifact cleanup (parity: `cleanupArtifacts`).
pub fn cleanup_artifacts(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    // Compiled once: fancy-regex compilation per message was the single
    // largest caveman cost (five patterns x every message).
    static RE_SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?<=\S)[ \t]{2,}").unwrap());
    static RE_BEFORE_PUNCT: Lazy<Regex> = Lazy::new(|| Regex::new(r"[ \t]+([,.;:!?])").unwrap());
    // Never collapse "..": ranges (1..100), ellipses and decimal-ish
    // spellings are semantic. Only shouty !/? runs collapse.
    static RE_REPEAT_PUNCT: Lazy<Regex> = Lazy::new(|| Regex::new(r"([!?]){2,}").unwrap());
    let out = RE_SPACES.replace_all(text, " ");
    let out = RE_BEFORE_PUNCT.replace_all(&out, "$1");
    let out = RE_REPEAT_PUNCT.replace_all(&out, "$1");
    let mut per_line = String::new();
    for line in out.split('\n') {
        per_line.push_str(line.trim_end());
        per_line.push('\n');
    }
    let trimmed = per_line.trim_matches('\n');
    static RE_NL: Lazy<Regex> = Lazy::new(|| Regex::new(r"\n{3,}").unwrap());
    RE_NL.replace_all(trimmed, "\n\n").into_owned()
}

/// Sentence recapitalization (parity: `recapitalizeSentences`).
pub fn recapitalize_sentences(text: &str) -> String {
    static RE: Lazy<Regex> =
        Lazy::new(|| Regex::new(r"(^|[.!?][ \t]|\n[ \t]*)([a-z])").unwrap());
    RE.replace_all(text, |caps: &fancy_regex::Captures| {
        let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let ch = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        format!("{prefix}{}", ch.to_uppercase())
    })
    .into_owned()
}

/// Skip prose normalization when the text is dominated by raw code (parity:
/// `isCodeDominantText` — conservative, biases toward less compression).
pub fn is_code_dominant_text(text: &str) -> bool {
    let mut total = 0usize;
    let mut code_like = 0usize;
    for line in text.split('\n').filter(|l| !l.trim().is_empty()) {
        total += 1;
        if is_code_like_line(line) {
            code_like += 1;
        }
    }
    if total < 3 {
        return false;
    }
    code_like as f64 / total as f64 >= 0.3
}

fn is_code_like_line(line: &str) -> bool {
    let l = line.trim_start();
    [
        "import ", "export ", "function ", "class ", "const ", "let ", "var ", "return ",
        "if(", "if (", "for(", "for (", "while(", "while (",
    ]
    .iter()
    .any(|p| l.starts_with(p))
}

/// Compression statistics (parity: CompressionStats essentials).
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct CompressionStats {
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    pub savings_percent: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub techniques_used: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules_applied: Vec<String>,
    /// LRC per-bucket ledger: (bucket, original tokens, compressed tokens).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub buckets: Vec<(&'static str, i64, i64)>,
    /// Calibrated (CJK-aware) estimate, when an engine computed one. The
    /// gateway's default `chars/4` estimate under-reports real token counts by
    /// ~30% on agent traffic, so LRC reports its savings against this instead.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub calibrated: Option<(i64, i64)>,
}

impl CompressionStats {
    pub fn compute(original: i64, compressed: i64, mut techniques: Vec<String>, rules: Vec<String>) -> Self {
        let savings = if original > 0 {
            ((original - compressed) as f64 / original as f64 * 10000.0).round() / 100.0
        } else {
            0.0
        };
        let mut unique_techniques = Vec::new();
        for technique in techniques.drain(..) {
            if !unique_techniques.iter().any(|item| item == &technique) {
                unique_techniques.push(technique);
            }
        }
        Self {
            original_tokens: original,
            compressed_tokens: compressed,
            savings_percent: savings,
            techniques_used: unique_techniques,
            // Keep rule occurrences so response annotations can report counts.
            rules_applied: rules,
            buckets: Vec::new(),
            calibrated: None,
        }
    }
}

/// Caveman config (parity: `DEFAULT_CAVEMAN_CONFIG`).
#[derive(Debug, Clone)]
pub struct CavemanConfig {
    pub intensity: Intensity,
    pub compress_roles: Vec<String>,
    pub skip_rules: Vec<String>,
    pub min_message_length: usize,
}

impl Default for CavemanConfig {
    fn default() -> Self {
        Self {
            intensity: Intensity::Lite,
            compress_roles: vec!["user".to_string()],
            skip_rules: Vec::new(),
            min_message_length: 50,
        }
    }
}

fn role_selected(config: &CavemanConfig, role: &str) -> bool {
    config.compress_roles.iter().any(|r| r == role)
}

fn compress_text_for_role(text: &str, role: &str, config: &CavemanConfig, applied: &mut Vec<String>) -> String {
    if text.len() < config.min_message_length {
        return text.to_string();
    }
    // Structured payloads are not prose: unfenced JSON/YAML values and
    // keys were rewritten by phrase rules. Leave them verbatim.
    let trimmed = text.trim_start();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && serde_json::from_str::<Value>(trimmed).is_ok()
    {
        return text.to_string();
    }
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() >= 3 {
        let yaml_like = lines
            .iter()
            .filter(|l| {
                let t = l.trim_start();
                t.split_once(':')
                    .is_some_and(|(k, _)| {
                        !k.is_empty()
                            && k.chars().all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
                    })
            })
            .count();
        if yaml_like * 2 >= lines.len() {
            return text.to_string();
        }
    }
    let should_preserve = has_protected_structure(text);
    let (working, blocks) = if should_preserve {
        extract_preserved_blocks(text, &[])
    } else {
        (text.to_string(), Vec::new())
    };

    // Run rules + cleanup to a bounded fixpoint. A single pass was not
    // idempotent: `Hello, I want to ...` only exposes the anchored
    // filler-phrase rule after the opener rule (later in the table) has
    // run, so a second application — the post-translation pass, or a
    // stacked `standard+standard` — rewrote the text again and broke
    // the frozen prompt-cache prefix. The keyword prefilter is also
    // recomputed per pass, since an earlier rule can create the keyword
    // a later rule needs.
    let mut text_out = working;
    let mut any_applied = false;
    let mut recorded: Vec<&'static str> = Vec::new();
    for _ in 0..3 {
        let before = text_out.clone();
        let padded_lower = format!(" {} ", text_out.to_lowercase());
        for (idx, r) in RULES.iter().enumerate() {
            if !config.skip_rules.is_empty() && config.skip_rules.iter().any(|s| *s == r.name) {
                continue;
            }
            let ctx_ok = r.context == Ctx::All
                || (role == "user" && r.context == Ctx::User)
                || (role == "assistant" && r.context == Ctx::Assistant);
            if !ctx_ok {
                continue;
            }
            if config.intensity.rank() < r.min_intensity.rank() {
                continue;
            }
            if !should_attempt_rule(r.name, &padded_lower) {
                continue;
            }
            if let Some(Some(re)) = COMPILED.get(idx) {
                if let Some(next) = apply_one_rule(&text_out, re, r) {
                    any_applied = true;
                    if !recorded.contains(&r.name) {
                        recorded.push(r.name);
                        applied.push(r.name.to_string());
                    }
                    text_out = next;
                }
            }
        }
        if !any_applied {
            // No rule fired: return the original bytes verbatim. Cleanup
            // used to run unconditionally, rewriting double spaces,
            // ellipses and sentence case in messages caveman had no
            // business touching — changing the cached prefix for zero
            // (or negative) savings.
            return text.to_string();
        }
        if !is_code_dominant_text(&text_out) {
            text_out = recapitalize_sentences(&cleanup_artifacts(&text_out));
        }
        if text_out == before {
            break;
        }
    }

    // Restore is the LAST step: running cleanup on the restored text would
    // re-process the preserved blocks — collapsing the indentation of a diff's
    // `+/-` lines and losing the patch we just saved. Cleanup already ran on
    // the masked text above, so the seams are tidied without touching what
    // was protected.
    if blocks.is_empty() {
        text_out
    } else {
        restore_preserved_blocks(&text_out, &blocks)
    }
}

/// Compress a text part generically (used by other engines via caveman rules).
pub fn apply_rules_to_text(text: &str, role: &str, config: &CavemanConfig, applied: &mut Vec<String>) -> String {
    compress_text_for_role(text, role, config, applied)
}

/// Apply the caveman rule engine to an openai-shaped `messages` array
/// (parity: `cavemanCompress`). Returns the new messages array + stats.
pub fn caveman_compress(messages: &Value, config: &CavemanConfig) -> (Value, CompressionStats) {
    let empty: Vec<Value> = Vec::new();
    let arr = messages.as_array().unwrap_or(&empty);
    // The LAST user message is the instruction the model is acting on right
    // now: rewriting it changes the task mid-flight. The default config
    // compresses the `user` role, so without this guard the live instruction
    // was silently rewritten on every turn.
    let protected_last_user = arr
        .iter()
        .rposition(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"));
    let mut total_original = 0i64;
    let mut total_compressed = 0i64;
    let mut all_applied: Vec<String> = Vec::new();

    let new_messages: Vec<Value> = arr
        .iter()
        .enumerate()
        .map(|(idx, msg)| {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            let selected_role = role_selected(config, role) && Some(idx) != protected_last_user;
            let mut msg = msg.clone();

            match msg.get("content") {
                Some(Value::String(s)) => {
                    total_original += estimate_tokens(s);
                    if selected_role && s.len() >= config.min_message_length {
                        let compressed = compress_text_for_role(s, role, config, &mut all_applied);
                        msg["content"] = Value::String(compressed);
                        total_compressed += estimate_tokens(msg["content"].as_str().unwrap_or(""));
                    } else {
                        total_compressed += estimate_tokens(s);
                    }
                }
                Some(Value::Array(_)) => {
                    let joined = stringify_content(&msg["content"]);
                    total_original += estimate_tokens(&joined);
                    if joined.len() >= config.min_message_length && selected_role {
                        if let Some(parts) = msg.get_mut("content").and_then(|c| c.as_array_mut()) {
                            for p in parts.iter_mut() {
                                if p.get("type").and_then(|t| t.as_str()) == Some("text") {
                                    if let Some(text) = p.get("text").and_then(|t| t.as_str()) {
                                        let compressed = compress_text_for_role(text, role, config, &mut all_applied);
                                        p["text"] = Value::String(compressed);
                                    }
                                }
                            }
                        }
                        total_compressed += estimate_tokens(&stringify_content(&msg["content"]));
                    } else {
                        total_compressed += estimate_tokens(&joined);
                    }
                }
                _ => {
                    // non-text content (images etc.) passes through untouched
                }
            }
            msg
        })
        .collect();

    let techniques = if all_applied.is_empty() {
        Vec::new()
    } else {
        vec!["caveman-rules".to_string()]
    };
    let stats = CompressionStats::compute(total_original, total_compressed, techniques, all_applied);
    (Value::Array(new_messages), stats)
}

fn stringify_content(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pleasantries_removed_lite_user() {
        // A trailing user message marks the first as *historical*: the last
        // user turn is the live instruction and is never compressed.
        let msgs = json!([
            {"role": "user", "content": "Hello, sure, thanks — please fix the login bug in the auth module. The session token expires after five minutes and the refresh flow never gets triggered, which breaks every automated test we run nightly."},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let target = 0usize;
        let (out, stats) = caveman_compress(&msgs, &CavemanConfig::default());
        let text = out[target]["content"].as_str().unwrap();
        assert!(!text.contains("thanks"));
        assert!(!text.contains("please"));
        assert!(stats.compressed_tokens < stats.original_tokens);
        assert!(stats.rules_applied.iter().any(|r| r == "pleasantries" || r == "polite_framing"));
    }



    #[test]
    fn system_role_skipped_by_default() {
        let msgs = json!([
            {"role": "system", "content": "thanks, sure — please remember to check the thing, the system prompt stays intact and unchanged by the caveman rules at any intensity level at all."},
            {"role": "user", "content": "thanks, sure — please fix the bug quickly, the request message gets compressed by the rules that are enabled for the user role by default at runtime."},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (out, _) = caveman_compress(&msgs, &CavemanConfig::default());
        assert!(out[0]["content"].as_str().unwrap().contains("thanks"));
        assert!(!out[1]["content"].as_str().unwrap().contains("thanks"));
    }

    #[test]
    fn short_messages_untouched() {
        let msgs = json!([{"role": "user", "content": "thanks, please fix it"}]);
        let (out, _) = caveman_compress(&msgs, &CavemanConfig::default());
        assert_eq!(out[0]["content"].as_str().unwrap(), "thanks, please fix it");
    }

    #[test]
    fn code_blocks_preserved() {
        let msgs = json!([{"role": "user", "content": "thanks a lot, please review this snippet:\n```rust\nfn main() { let a = 1; }\n```\nand also the module the function the request implements the thing for the purpose of the test, it is important to note that this is very long filler text around the code block for the caveman rules to trigger properly and the article removal at full intensity would apply here."}]);
        let cfg = CavemanConfig { intensity: Intensity::Lite, compress_roles: vec!["user".into()], ..Default::default() };
        let (out, _) = caveman_compress(&msgs, &cfg);
        let text = out[0]["content"].as_str().unwrap();
        assert!(text.contains("```rust\nfn main() { let a = 1; }\n```"), "fence intact: {text}");
    }

    #[test]
    fn assistant_context_rules() {
        let msgs = json!([{"role": "assistant", "content": "To recap the findings: we discussed the parser rewrite and the migration plan and decided to proceed with the staged rollout of the new parser across the workspace next week."}]);
        let (out, stats) = caveman_compress(
            &msgs,
            &CavemanConfig { compress_roles: vec!["assistant".into()], ..Default::default() },
        );
        let text = out[0]["content"].as_str().unwrap();
        assert!(text.contains("Summary:"), "summary rule applied: {text}");
        assert!(stats.rules_applied.iter().any(|r| r == "summary_replacement"));
    }

    #[test]
    fn compression_is_idempotent() {
        // The opener rule exposes the anchored filler rule only after it
        // runs; a single pass rewrote this again on re-application.
        let msgs = json!([
            {"role": "user", "content": "Hello, I want to fix the login bug in the auth module because the session token expires after five minutes and the refresh flow never triggers during the nightly automated test runs at all."},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (once, _) = caveman_compress(&msgs, &CavemanConfig::default());
        let (twice, _) = caveman_compress(&once, &CavemanConfig::default());
        assert_eq!(once, twice);
        assert!(!once[0]["content"].as_str().unwrap().to_lowercase().contains("i want to"));
    }

    #[test]
    fn no_rule_fired_means_verbatim_bytes() {
        // Cleanup must not rewrite a message no rule touched.
        let original = "the  config   lives in the repo... and the values are listed below for reference during the migration review meeting tomorrow morning";
        let msgs = json!([
            {"role": "user", "content": original},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (out, stats) = caveman_compress(&msgs, &CavemanConfig::default());
        assert_eq!(out[0]["content"].as_str().unwrap(), original);
        assert!(stats.rules_applied.is_empty());
    }

    #[test]
    fn stats_shape() {
        let msgs = json!([
            {"role": "user", "content": "thanks thanks thanks, please please fix the thing now, the build is broken and every test fails constantly all the time and it is really quite extremely annoying to deal with this every single day without any end in sight whatsoever."},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (_, stats) = caveman_compress(&msgs, &CavemanConfig::default());
        assert!(stats.original_tokens > 0);
        assert!(stats.savings_percent > 0.0);
        assert!(!stats.rules_applied.is_empty());
    }
}

#[cfg(test)]
mod last_user_protection_tests {
    use super::*;
    use serde_json::json;

    /// The last user message is the instruction the model is acting on.
    /// The default config compresses the `user` role, so without a guard the
    /// live task was rewritten on every turn.
    #[test]
    fn the_last_user_message_is_untouched() {
        let instruction = format!(
            "IMPORTANT: {} compute the answer for request 42 exactly as specified",
            "A".repeat(120)
        );
        // A real rule trigger: a message no rule fires on now stays
        // byte-identical by design (cleanup alone must not rewrite it).
        let history = format!(
            "thanks, please earlier you did things and stuff here {}",
            "B".repeat(120)
        );
        let msgs = json!([
            {"role": "system", "content": "you are a bot"},
            {"role": "user", "content": history},
            {"role": "assistant", "content": "ok"},
            {"role": "user", "content": instruction}
        ]);
        let cfg = CavemanConfig::default();
        assert!(
            role_selected(&cfg, "user"),
            "the default config must compress user, or this test proves nothing"
        );
        let (out, _stats) = caveman_compress(&msgs, &cfg);
        let arr = out.as_array().unwrap();
        assert_eq!(
            arr[3]["content"].as_str().unwrap(),
            instruction,
            "the live instruction was rewritten"
        );
        // the earlier user message is still fair game
        assert_ne!(
            arr[1]["content"].as_str().unwrap(),
            history,
            "historical user text should still be compressed"
        );
    }
}

#[cfg(test)]
mod historical_diff_tests {
    use super::*;
    use serde_json::json;

    const DIFF: &str = "@@ -12,7 +12,7 @@ fn draw_panel(p: &Panel) {\n context line\n-    the old line is removed\n+    the new line is added\n";

    /// N1(b): a bare unified diff in a *historical* turn must survive the
    /// engine verbatim. Full intensity used to strip articles inside the
    /// `+/-` lines and eat context-line indentation.
    #[test]
    fn a_historical_diff_survives_full_intensity() {
        let history = format!("earlier work:\n{DIFF}\nand some chatter about it");
        let msgs = json!([
            {"role": "user", "content": history},
            {"role": "user", "content": "now the live instruction that must stay"}
        ]);
        let cfg = CavemanConfig { intensity: Intensity::Lite, compress_roles: vec!["user".into()], ..Default::default() };
        let (out, _stats) = caveman_compress(&msgs, &cfg);
        let got = out[0]["content"].as_str().unwrap();
        assert!(
            got.contains(DIFF.trim_end()),
            "the patch was altered:\n--- got ---\n{got}\n--- want ---\n{DIFF}"
        );
    }

    #[test]
    fn roxy1_caveman_keeps_negation_hedges_quotes_and_ranges() {
        let original = "thanks, please note there is no problem with the range 1..100 and it will probably work; the label \"no problem at all\" must stay exactly as written for the migration review meeting tomorrow morning";
        let msgs = json!([
            {"role": "user", "content": original},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (out, _) = caveman_compress(&msgs, &CavemanConfig::default());
        let text = out[0]["content"].as_str().unwrap();
        assert!(text.contains("no problem with the range 1..100"), "{text}");
        assert!(text.contains("probably"), "{text}");
        assert!(text.contains("\"no problem at all\""), "{text}");
    }

    #[test]
    fn roxy1_caveman_leaves_json_payload_verbatim() {
        let original = "{\"note\": \"thanks, please keep this value exactly\", \"count\": 3, \"range\": \"1..100\"}";
        let msgs = json!([
            {"role": "user", "content": original},
            {"role": "user", "content": "and now the live instruction that must stay verbatim for the current turn"}
        ]);
        let (out, _) = caveman_compress(&msgs, &CavemanConfig::default());
        assert_eq!(out[0]["content"].as_str().unwrap(), original);
    }

}
