use serde_json::{Value, json};

pub fn approvals(title: &str, detail: &Value, choices: &[(&str, &str, bool)]) -> Value {
    let actions = choices
        .iter()
        .enumerate()
        .map(|(i, (id, label, accept))| {
            json!({
                "id":id,"label":label,"accepted":accept,
                "style":if i==0 && *accept {"primary"} else {"secondary"}
            })
        })
        .collect::<Vec<_>>();
    let detail = detail.as_str().map(str::to_owned).unwrap_or_else(|| {
        if detail.is_null() {
            String::new()
        } else {
            serde_json::to_string_pretty(detail).unwrap_or_default()
        }
    });
    json!({"title":"Tool approval","summary":title,"detail":detail,
        "kind":{"kind":"approval","actions":actions}})
}

pub fn permissions(title: &str, detail: &Value, always: bool, once: bool) -> Value {
    let mut choices = Vec::new();
    if always {
        choices.push(("always", "Allow Always", true));
    }
    if once {
        choices.push(("once", "Allow Once", true));
    }
    choices.push(("deny", "Decline", false));
    approvals(title, detail, &choices)
}

fn option(id: &str, label: &str, description: &str) -> Value {
    json!({"id":id,"label":label,"description":description})
}

fn text_input(required: bool) -> Value {
    json!({"type":"text","required":required})
}

fn choice_input(options: Vec<Value>, multi: bool, required: bool) -> Value {
    if options.is_empty() {
        return text_input(required);
    }
    if multi || !required {
        json!({"type":"multi_choice","options":options,"required":required,
            "min":u32::from(required),"max":if multi {None} else {Some(1)}})
    } else {
        json!({"type":"single_choice","options":options})
    }
}

pub fn question_id(q: &Value, index: usize) -> String {
    q["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("q{index}"))
}

pub fn questions(title: &str, questions: &Value) -> Option<Value> {
    let mut steps = Vec::new();
    for (i, q) in questions.as_array()?.iter().enumerate() {
        let id = question_id(q, i);
        let text = q["question"].as_str()?;
        let multi = q["multiSelect"] == true || q["multi_select"] == true;
        let options = q["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                let label = v["label"].as_str().or_else(|| v.as_str())?;
                Some(option(
                    label,
                    label,
                    v["description"].as_str().unwrap_or_default(),
                ))
            })
            .collect::<Vec<_>>();
        let custom = !options.is_empty() && (q["isOther"] == true || q["hideOther"] == false);
        let input = choice_input(options, multi, !custom);
        steps.push(json!({"id":id,"title":text,"description":q["context"].as_str().unwrap_or_default(),"input":input}));
        if custom {
            steps.push(
                json!({"id":format!("other:{id}"),"title":"Other answer (optional)",
                "description":text,"input":text_input(false)}),
            );
        }
    }
    (!steps.is_empty())
        .then(|| json!({"title":title,"kind":{"kind":"questionnaire","steps":steps}}))
}

pub fn values(response: &Value, id: &str) -> Vec<String> {
    let find = |key: &str| {
        response["answers"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["step_id"] == key)
    };
    if let Some(text) = find(&format!("other:{id}"))
        .and_then(|a| a["text"].as_str())
        .filter(|s| !s.trim().is_empty())
    {
        return vec![text.to_owned()];
    }
    let Some(answer) = find(id) else {
        return vec![];
    };
    if let Some(text) = answer["text"].as_str().filter(|s| !s.trim().is_empty()) {
        return vec![text.to_owned()];
    }
    answer["selected"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn schema(p: &Value) -> &Value {
    p.get("requestedSchema")
        .or_else(|| p.get("requested_schema"))
        .unwrap_or(&Value::Null)
}

fn enum_values(field: &Value) -> Vec<Value> {
    let values = field
        .get("enum")
        .or_else(|| field.get("oneOf"))
        .or_else(|| field.get("anyOf"));
    values
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .filter_map(|(i, v)| {
            let id = v.as_str().or_else(|| v["const"].as_str())?;
            let label = v["title"]
                .as_str()
                .or_else(|| field["enumNames"][i].as_str())
                .unwrap_or(id);
            Some(option(
                id,
                label,
                v["description"].as_str().unwrap_or_default(),
            ))
        })
        .collect()
}

fn form_input(field: &Value, required: bool) -> Value {
    match field["type"].as_str() {
        Some("boolean") => choice_input(
            vec![option("true", "Yes", ""), option("false", "No", "")],
            false,
            required,
        ),
        Some("array") => {
            let mut input = choice_input(enum_values(&field["items"]), true, required);
            if field["minItems"].is_number() {
                input["min"] = field["minItems"].clone();
            }
            if field["maxItems"].is_number() {
                input["max"] = field["maxItems"].clone();
            }
            input
        }
        _ => {
            let mut input = choice_input(enum_values(field), false, required);
            if input["type"] == "text" {
                input["max_length"] = field["maxLength"].clone();
                if let Some(default) = field.get("default") {
                    input["default_value"] = json!(
                        default
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| default.to_string())
                    );
                }
            }
            input
        }
    }
}

pub fn form(p: &Value) -> Value {
    let schema = schema(p);
    let title = p["message"].as_str().unwrap_or("Agent request");
    let mut steps = Vec::new();
    for (name, field) in schema["properties"].as_object().into_iter().flatten() {
        let required = schema["required"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == name));
        let input = form_input(field, required);
        let title = field["title"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(name);
        steps.push(json!({"id":name,"title":title,"input":input,"description":field["description"].as_str().unwrap_or_default()}));
    }
    if steps.is_empty() {
        let mut dialog = approvals(
            title,
            &p["url"],
            &[("accept", "Continue", true), ("decline", "Decline", false)],
        );
        dialog["title"] = json!("Agent request");
        return dialog;
    }
    json!({"title":title,"kind":{"kind":"questionnaire","steps":steps}})
}

fn cast(field: &Value, values: Vec<String>) -> Option<Value> {
    let first = values.first()?;
    match field["type"].as_str() {
        Some("array") => Some(json!(values)),
        Some("integer") => first.parse::<i64>().ok().map(Value::from),
        Some("number") => first
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .map(Value::from),
        Some("boolean") => first.parse::<bool>().ok().map(Value::from),
        _ => Some(json!(first)),
    }
}

pub fn form_result(p: &Value, response: &Value) -> Value {
    if response["status"] == "rejected" {
        return json!({"action":"decline"});
    }
    if response["status"] != "resolved" {
        return json!({"action":"cancel"});
    }
    if p["mode"] == "url" {
        return json!({"action":"accept"});
    }
    let s = schema(p);
    let mut content = json!({});
    for (name, field) in s["properties"].as_object().into_iter().flatten() {
        if let Some(value) = cast(field, values(response, name)) {
            content[name] = value;
        } else if s["required"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == name))
        {
            return json!({"action":"cancel"});
        }
    }
    json!({"action":"accept","content":content})
}

pub fn rpc(id: &Value, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
