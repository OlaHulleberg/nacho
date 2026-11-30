use nacho_contracts::llm::TokenUsage;
use serde_json::json;

use crate::{anthropic, gemini, openai};

fn usage_of(reply: nacho_contracts::llm::CompleteRes) -> TokenUsage {
    reply.usage.expect("usage")
}

#[test]
fn anthropic_prompt_tokens_include_cache_reads_and_writes() {
    let raw = r#"{"content":[{"type":"text","text":"Hi"}],"stop_reason":"end_turn","usage":{"input_tokens":12,"cache_read_input_tokens":30,"cache_creation_input_tokens":8,"output_tokens":7}}"#;
    let usage = usage_of(anthropic::parse_response(raw).expect("parse"));
    assert_eq!(
        usage,
        TokenUsage {
            prompt_tokens: 50,
            completion_tokens: 7,
            cache_read: 30,
            cache_write: 8,
        }
    );
}

#[test]
fn anthropic_stream_reads_cache_counters_from_message_start() {
    let body = r#"data: {"type":"message_start","message":{"usage":{"input_tokens":4,"cache_read_input_tokens":20,"cache_creation_input_tokens":6,"output_tokens":1}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}

data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":9}}

data: {"type":"message_stop"}
"#;
    let usage = usage_of(anthropic::parse_stream(body).expect("parse"));
    assert_eq!(usage.prompt_tokens, 30);
    assert_eq!(usage.completion_tokens, 9);
    assert_eq!(usage.cache_read, 20);
    assert_eq!(usage.cache_write, 6);
}

#[test]
fn openai_cached_tokens_are_part_of_prompt_tokens() {
    let raw = r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":64}}}"#;
    let usage = usage_of(openai::parse_response(raw).expect("parse"));
    assert_eq!(usage.prompt_tokens, 100);
    assert_eq!(usage.cache_read, 64);
    assert_eq!(usage.cache_write, 0);
}

#[test]
fn openai_compatible_cache_hit_alias_is_read() {
    let raw = r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":80,"completion_tokens":2,"prompt_cache_hit_tokens":48,"prompt_cache_miss_tokens":32}}"#;
    let usage = usage_of(openai::parse_response(raw).expect("parse"));
    assert_eq!(usage.prompt_tokens, 80);
    assert_eq!(usage.cache_read, 48);
}

#[test]
fn gemini_cached_content_tokens_are_read() {
    let raw = r#"{"candidates":[{"content":{"parts":[{"text":"Hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":90,"candidatesTokenCount":4,"cachedContentTokenCount":60}}"#;
    let usage = usage_of(gemini::parse_response(raw).expect("parse"));
    assert_eq!(usage.prompt_tokens, 90);
    assert_eq!(usage.cache_read, 60);
}

#[test]
fn usage_without_cache_fields_keeps_the_old_wire_shape() {
    let old: TokenUsage =
        serde_json::from_value(json!({ "prompt_tokens": 3, "completion_tokens": 2 }))
            .expect("old payload");
    assert_eq!(old.cache_read, 0);
    assert_eq!(old.cache_write, 0);
    assert_eq!(
        serde_json::to_value(&old).expect("encode"),
        json!({ "prompt_tokens": 3, "completion_tokens": 2 })
    );
    let cached = TokenUsage {
        cache_read: 5,
        ..old
    };
    assert_eq!(serde_json::to_value(&cached).expect("encode")["cache_read"], json!(5));
}
