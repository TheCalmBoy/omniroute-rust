//! `requiresPlainStringContent` parity (upstream
//! `open-sse/config/providers/shared.ts:271-278`,
//! `open-sse/translator/request/openai-responses.ts:248,1148-1161`).
//!
//! The fork used to collapse a single-text-part content array to a plain
//! string for *every* provider. Upstream only does that for providers that
//! declare the flag. These tests pin both directions plus the dynamic
//! registration path that lets a custom endpoint opt in.

use omniroute_rust::registry::{static_registry, DynamicFlags, Registry};
use omniroute_rust::translate::responses::{responses_request_to_chat, responses_request_to_chat_for};
use serde_json::json;

fn single_text_body() -> serde_json::Value {
    json!({
        "model": "openai-compatible-horde",
        "input": [
            {"type": "message", "role": "user",
             "content": [{"type": "input_text", "text": "hi"}]}
        ]
    })
}

#[test]
fn plain_string_content_flag_gates_single_text_collapse() {
    let body = single_text_body();

    let flagged = responses_request_to_chat_for(&body, true);
    assert_eq!(flagged["messages"][0]["role"], "user");
    assert!(flagged["messages"][0]["content"].is_string());
    assert_eq!(flagged["messages"][0]["content"], json!("hi"));

    let plain = responses_request_to_chat_for(&body, false);
    assert!(plain["messages"][0]["content"].is_array());
    assert_eq!(
        plain["messages"][0]["content"],
        json!([{"type": "text", "text": "hi"}])
    );

    // The legacy 1-arg form is upstream's default: no provider hint ⇒ no collapse.
    assert_eq!(responses_request_to_chat(&body), plain);
}

#[test]
fn plain_string_content_never_touches_multipart_file_or_tool_content() {
    // text + image stays a two-part array even with the flag on.
    let multipart = json!({
        "model": "m",
        "input": [{"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": "look"},
            {"type": "input_image", "image_url": "https://x/y.png"}
        ]}]
    });
    let out = responses_request_to_chat_for(&multipart, true);
    let content = &out["messages"][0]["content"];
    assert_eq(output.json.con, json!(null));
    assert!(content.is_array());
    assert_eq!(content.as_array().unwrap().len(), 2);
    assert_eq!(content[0], json!({"type": "text", "text": "look"}));
    assert_eq!(content[1]["type"], json!("image_url"));

    // A lone file part stays an array.
    let file = json!({
        "model": "m",
        "input": [{"type": "message", "role": "user", "content": [
            {"type": "input_file", "filename": "a.pdf", "file_data": "data:application/pdf;base64,AA"}
        ]}]
    });
    let out = responses_request_to_chat_for(&file, true);
    let content = &out["messages"][0]["content"];
    assert!(content.is_array());
    assert_eq!(content[0]["type"], json!("file"));
    assert_eq!(content[0]["file"]["filename"], json!("a.pdf"));

    // function_call + function_call_output keeps the tool content a string.
    let tools = json!({
        "model": "m",
        "input": [
            {"type": "function_call", "call_id": "c1", "name": "f", "arguments": "{}"},
            {"type": "function_call_output", "call_id": "c1", "output": "ok"}
        ]
    });
    let out = responses_request_to_chat_for(&tools, true);
    assert_eq!(out["messages"][1]["role"], json!("tool"));
    assert_eq!(out["messages"][1]["content"], json!("ok"));
}

#[test]
fn plain_string_content_requires_string_text_and_text_type() {
    // Non-string text is never collapsed.
    let numeric = json!({
        "model": "m",
        "input": [{"type": "message", "role": "user", "content": [
            {"type": "input_text", "text": 42}
        ]}]
    });
    let out = responses_request_to_chat_for(&numeric, true);
    assert!(out["messages"][0]["content"].is_array());

    // A lone image_url part is never collapsed.
    let image_only = json!({
        "model": "m",
        "input": [{"type": "message", "role": "user", "content": [
            {"type": "input_image", "image_url": "https://x/y.png"}
        ]}]
    });
    let out = responses_request_to_chat_for(&image_only, true);
    assert!(out["messages"][0]["content"].is_array());
}

#[test]
fn dynamic_registration_carries_the_plain_string_flag() {
    let reg = Registry::new(static_registry());

    reg.register_dynamic(
        "openai-compatible-plain-default",
        Some("http://127.0.0.1:9/v1".into()),
        Some("responses".into()),
        None,
        vec![],
    );
    assert!(!reg.requires_plain_string_content("openai-compatible-plain-default"));
    assert!(
        !reg.get("openai-compatible-plain-default")
            .unwrap()
            .requires_plain_string_content
    );

    // Unknown provider is false, matching `getRegistryEntry(p)?.flag === true`.
    assert!(!reg.requires_plain_string_content("no-such-provider"));

    // Opt-in through the flag-carrying registration.
    reg.register_dynamic_with(
        "openai-compatible-horde",
        Some("http://127.0.0.1:9/v1".into()),
        Some("responses".into()),
        None,
        vec![],
        DynamicFlags { requires_plain_string_content: true },
    );
    assert!(reg.requires_plain_string_content("openai-compatible-horde"));

    // In-place flip must not lose the entry's model list.
    let models = reg.get("openai-compatible-horde").unwrap().default_models.clone();
    reg.set_requires_plain_string_content("openai-compatible-horde", false);
    assert!(!reg.requires_plain_string_content("openai-compatible-horde"));
    assert_eq!(
        reg.get("openai-compatible-horde").unwrap().default_models,
        models
    );
}
