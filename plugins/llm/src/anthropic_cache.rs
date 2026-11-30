use serde_json::{Value, json};

fn cache_control() -> Value {
    json!({ "type": "ephemeral" })
}

fn mark(value: &mut Value) {
    if let Some(object) = value.as_object_mut() {
        object.insert("cache_control".to_owned(), cache_control());
    }
}

fn is_cacheable_block(block: &Value) -> bool {
    let Some(object) = block.as_object() else {
        return false;
    };
    if object.get("type").and_then(Value::as_str) != Some("text") {
        return true;
    }
    object
        .get("text")
        .and_then(Value::as_str)
        .is_some_and(|text| !text.trim().is_empty())
}

pub fn cached_system(text: &str) -> Value {
    json!([{
        "type": "text",
        "text": text,
        "cache_control": cache_control()
    }])
}

pub fn mark_last_tool(tools: &mut [Value]) {
    if let Some(last) = tools.last_mut() {
        mark(last);
    }
}

pub fn mark_last_message_block(messages: &mut [Value]) {
    for message in messages.iter_mut().rev() {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        if let Some(block) = blocks
            .iter_mut()
            .rev()
            .find(|block| is_cacheable_block(block))
        {
            mark(block);
            return;
        }
    }
}
