use std::sync::OnceLock;

use nacho_contracts::http::{HttpRequest, HttpResponse};
use nacho_contracts::services;
use serde_json::{Value, json};

use crate::api;
use crate::fault::Fault;
use crate::rt::block_on;
use crate::transport::Transport;

struct Stream {
    request: OnceLock<Value>,
    events: &'static str,
}

impl Transport for Stream {
    async fn request(&self, _: &HttpRequest) -> Result<HttpResponse, Fault> {
        Err(Fault::new("unexpected", "expected streaming HTTP"))
    }

    async fn call(&self, service: &str, method: &str, input: &Value) -> Result<Value, Fault> {
        assert_eq!((service, method), (services::HTTP, "request_stream"));
        assert!(self.request.set(input.clone()).is_ok(), "duplicate request");
        Ok(json!({"status": 200, "body": self.events}))
    }
}

fn stream_request(provider: &str, model: &str) -> Value {
    json!({
        "config": { "provider": provider, "model": model, "api_key": "sk-test" },
        "messages": [ { "role": "user", "content": "hello" } ],
        "stream_session_id": "sess-1"
    })
}

const OPENAI_SSE: &str = r#"data: {"choices":[{"delta":{"content":"Hel"}}]}

data: {"choices":[{"delta":{"content":"lo"}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"code_exec","arguments":"{\"code\":"}}]}}]}

data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"ls\"}"}}]},"finish_reason":"tool_calls"}]}

data: {"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":3}}

data: [DONE]
"#;

const ANTHROPIC_SSE: &str = r#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":11,"output_tokens":1}}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}

data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":" there"}}

data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"code_exec","input":{}}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"code\":"}}

data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"ls\"}"}}

data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}

data: {"type":"message_stop"}
"#;

const GEMINI_SSE: &str = r#"data: {"candidates":[{"content":{"parts":[{"text":"Hel"}]}}]}

data: {"candidates":[{"content":{"parts":[{"text":"lo"},{"functionCall":{"name":"code_exec","args":{"code":"ls"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":2}}
"#;

#[test]
fn streaming_protocols_preserve_text_tool_calls_and_usage() -> Result<(), Fault> {
    let cases = [
        (
            "openai-compatible",
            "gpt-4o-mini",
            OPENAI_SSE,
            "Hello",
            "tool_calls",
            "call_1",
            (5, 3),
        ),
        (
            "anthropic",
            "claude-sonnet-4-5",
            ANTHROPIC_SSE,
            "Hi there",
            "tool_use",
            "toolu_1",
            (11, 9),
        ),
        (
            "gemini",
            "gemini-2.5-pro",
            GEMINI_SSE,
            "Hello",
            "STOP",
            "call_0",
            (7, 2),
        ),
    ];
    for (provider, model, events, text, finish, id, (prompt, completion)) in cases {
        let stream = Stream {
            request: OnceLock::new(),
            events,
        };
        let body = serde_json::to_vec(&stream_request(provider, model))?;
        let reply = block_on(api::handle(&stream, "complete", &body))?;
        assert_eq!(reply["content"], text, "{provider}");
        assert_eq!(reply["finish_reason"], finish, "{provider}");
        let tool = &reply["tool_calls"][0];
        assert_eq!(tool["id"], id, "{provider}");
        assert_eq!(tool["name"], "code_exec", "{provider}");
        assert_eq!(tool["arguments"], r#"{"code":"ls"}"#, "{provider}");
        assert_eq!(reply["usage"]["prompt_tokens"], prompt, "{provider}");
        assert_eq!(
            reply["usage"]["completion_tokens"], completion,
            "{provider}"
        );

        let request = stream.request.into_inner().expect("missing HTTP request");
        assert_stream_request(provider, model, &request)?;
    }
    Ok(())
}

fn assert_stream_request(provider: &str, model: &str, request: &Value) -> Result<(), Fault> {
    assert_eq!(request["session_id"], "sess-1", "{provider}");
    assert_eq!(request["protocol"], provider);
    if provider == "gemini" {
        assert_eq!(
            request["url"],
            format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model}:streamGenerateContent?alt=sse&key=sk-test"
            )
        );
    } else {
        let body: Value = serde_json::from_str(request["body"].as_str().expect("missing body"))?;
        assert_eq!(body["stream"], true, "{provider}");
    }
    Ok(())
}
