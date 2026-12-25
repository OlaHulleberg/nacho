use crate::standard::{AcpConnection, Result};
use nacho_contracts::services;
use serde_json::{Value, json};

#[derive(Default)]
struct ReplayTurn {
    events: Vec<Value>,
    segments: std::collections::HashMap<(String, String), usize>,
}

impl ReplayTurn {
    fn add(&mut self, event: Value) {
        let p = &event["payload"];
        if event["kind"] == "agent_activity" && p["kind"] == "segment_revision" {
            if let Some(key) = segment(p, &p["data"])
                && let Some(index) = self.segments.get(&key)
            {
                self.events[*index]["payload"]["content"] = p["data"]["text"].clone();
            }
            return;
        }
        if event["kind"] == "assistant_message"
            && let Some(key) = segment(p, p)
        {
            self.segments.insert(key, self.events.len());
        }
        self.events.push(event);
    }

    async fn flush(&mut self, connection: &AcpConnection, session: &str) -> Result<()> {
        self.segments.clear();
        for event in self.events.drain(..) {
            connection.publish(session, &event, true).await?;
        }
        Ok(())
    }
}

fn segment(payload: &Value, data: &Value) -> Option<(String, String)> {
    Some((
        payload["operation_id"].as_str()?.into(),
        data["segment_id"].as_str()?.into(),
    ))
}

impl AcpConnection {
    pub(super) async fn history(&self, session: &str, mut seq: u64, replay: bool) -> Result<u64> {
        let mut turn = ReplayTurn::default();
        loop {
            let batch = self.events(session, seq).await?;
            let full = batch.len() >= 256;
            let previous = seq;
            for event in batch {
                let Some(next) = event["seq"].as_u64().filter(|n| *n > seq) else {
                    continue;
                };
                if replay {
                    if event["kind"] == "user_message" {
                        turn.flush(self, session).await?;
                    }
                    turn.add(event);
                } else {
                    self.publish(session, &event, false).await?;
                }
                seq = next;
            }
            if !full || seq == previous {
                turn.flush(self, session).await?;
                return Ok(seq);
            }
        }
    }

    pub(super) async fn initial_cursor(&self, session: &str) -> Result<u64> {
        let mut seq = self
            .state()
            .cursor
            .get(session)
            .copied()
            .unwrap_or_default();
        loop {
            let batch = self.events(session, seq).await?;
            let Some(next) = batch
                .last()
                .and_then(|e| e["seq"].as_u64())
                .filter(|n| *n > seq)
            else {
                return Ok(seq);
            };
            if batch.len() < 256 {
                return Ok(next);
            }
            seq = next;
        }
    }

    async fn events(&self, session: &str, after: u64) -> Result<Vec<Value>> {
        let mut result = self
            .rpc
            .call(
                services::SESSION,
                "get_events",
                json!({"session_id":session,"after_seq":after,"limit":256}),
            )
            .await?;
        Ok(result["events"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default())
    }

    pub(super) async fn publish(&self, session: &str, event: &Value, replay: bool) -> Result<()> {
        if event["session_id"] != session {
            return Ok(());
        }
        let payload = &event["payload"];
        let updates = match event["kind"].as_str() {
            Some("user_message") if replay => chunks(event, "user_message_chunk"),
            Some("assistant_message") => {
                let mut blocks = chunks(event, "agent_message_chunk");
                if !replay {
                    self.commit_draft(session, &mut blocks);
                }
                blocks
            }
            Some("reasoning_summary") => chunks(event, "agent_thought_chunk"),
            Some(kind @ ("tool_call" | "tool_update" | "tool_pending" | "tool_result")) => {
                tool(kind, payload).into_iter().collect()
            }
            Some("agent_activity") => self.activity(payload).into_iter().collect(),
            Some("context_updated")
                if payload["prompt_tokens"].is_u64() && payload["context_window"].is_u64() =>
            {
                vec![
                    json!({"sessionUpdate":"usage_update","used":payload["prompt_tokens"],"size":payload["context_window"]}),
                ]
            }
            _ => return Ok(()),
        };
        for update in updates {
            self.update(session, update).await?;
        }
        Ok(())
    }

    fn activity(&self, payload: &Value) -> Option<Value> {
        let state = self.state();
        let caps = state.capabilities.as_ref()?;
        let data = &payload["data"];
        if let Some(tag) = data["sessionUpdate"].as_str() {
            let supported = match tag {
                "agent_message_chunk" | "plan" | "session_info_update" | "usage_update" => true,
                "plan_update" | "plan_removed" => caps["plan"].is_object(),
                "notice" => caps["session"]["notices"].is_object(),
                "compaction_update" | "compaction_summary_chunk" => {
                    caps["session"]["compaction"].is_object()
                }
                "subagent_update" | "session_message" | "session_message_chunk" => {
                    caps["subagents"].is_object() && data.get("owner").is_none()
                }
                _ => false,
            };
            return supported.then(|| data.clone());
        }
        let data = data.get("params").unwrap_or(data);
        match payload["kind"].as_str()? {
            "plan" => plan(data),
            "session_info" if data["title"].is_string() => {
                Some(json!({"sessionUpdate":"session_info_update","title":data["title"]}))
            }
            "content" if block(data) => {
                Some(json!({"sessionUpdate":"agent_message_chunk","content":data}))
            }
            "notice" | "stream_gap" | "segment_revision"
                if caps["session"]["notices"].is_object() =>
            {
                notice(payload, data)
            }
            _ => None,
        }
    }
}

fn notice(payload: &Value, data: &Value) -> Option<Value> {
    let severity = match data["severity"].as_str().or_else(|| data["level"].as_str()) {
        Some(value @ ("info" | "warning" | "error")) => value,
        _ if payload["kind"] == "stream_gap" => "warning",
        _ => "info",
    };
    let title = match payload["kind"].as_str()? {
        "segment_revision" => "An earlier message was revised.",
        "stream_gap" => "Some session activity may be missing.",
        _ => data["title"]
            .as_str()
            .or_else(|| data["message"].as_str())?,
    };
    let detail = data["description"]
        .as_str()
        .or_else(|| data["text"].as_str());
    Some(json!({"sessionUpdate":"notice","severity":severity,"title":title,"description":detail}))
}

fn plan(data: &Value) -> Option<Value> {
    let steps = [
        &data["plan"],
        &data["entries"],
        &data["items"],
        &data["todos"],
    ]
    .into_iter()
    .find_map(Value::as_array)?;
    let entries = steps
        .iter()
        .filter_map(|step| {
            let text = step["step"]
                .as_str()
                .or_else(|| step["content"].as_str())
                .or_else(|| step["text"].as_str())?;
            let status = match step["status"].as_str() {
                Some("done" | "completed") => "completed",
                Some("inProgress" | "in_progress") => "in_progress",
                _ => "pending",
            };
            Some(json!({"content":text,"priority":"medium","status":status}))
        })
        .collect::<Vec<_>>();
    Some(json!({"sessionUpdate":"plan","entries":entries}))
}

fn chunks(event: &Value, tag: &str) -> Vec<Value> {
    let payload = &event["payload"];
    let id = format!("event-{}", event["seq"]);
    let mut chunks = Vec::new();
    if let Some(text) = payload["content"].as_str().filter(|s| !s.is_empty()) {
        chunks.push(
            json!({"sessionUpdate":tag,"messageId":id,"content":{"type":"text","text":text}}),
        );
    }
    for (key, kind) in [("images", "image"), ("audio", "audio")] {
        for media in payload[key].as_array().into_iter().flatten() {
            chunks.push(json!({"sessionUpdate":tag,"messageId":id,"content":{
                "type":kind,"mimeType":media["mime_type"],"data":media["data_base64"]}}));
        }
    }
    chunks
}

fn tool(kind: &str, payload: &Value) -> Option<Value> {
    let first = kind == "tool_call";
    let id = payload["call_id"].as_str()?;
    let status = match kind {
        "tool_result" if payload["ok"] == false || payload["result"]["ok"] == false => "failed",
        "tool_result" => "completed",
        "tool_pending" => "pending",
        _ if payload["status"] == "pending" => "pending",
        _ => "in_progress",
    };
    let mut body = json!({"sessionUpdate":if first {"tool_call"} else {"tool_call_update"},"toolCallId":id,"status":status});
    if first || payload["tool"].is_string() || payload["name"].is_string() {
        body["title"] = json!(
            payload["tool"]
                .as_str()
                .or_else(|| payload["name"].as_str())
                .unwrap_or("Tool")
        );
    }
    if let Some(raw) = payload.get("arguments").or_else(|| payload.get("code")) {
        body["rawInput"] = raw.clone();
    }
    let output = ["result", "output", "changes"]
        .into_iter()
        .find_map(|k| payload.get(k).filter(|v| !v.is_null()));
    if let Some(output) = output {
        body["rawOutput"] = output.clone();
        if let Some(text) = output
            .as_str()
            .or_else(|| output["output"].as_str())
            .or_else(|| output["summary"].as_str())
        {
            body["content"] = json!([{"type":"content","content":{"type":"text","text":text}}]);
        }
    }
    tool_metadata(&mut body, payload);
    if let Some(items) = payload["content"]
        .as_array()
        .or_else(|| output?.get("content")?.as_array())
    {
        let content: Vec<_> = items.iter().filter_map(tool_content).collect();
        if !content.is_empty() || items.is_empty() {
            body["content"] = Value::Array(content);
        }
    }
    Some(body)
}

fn tool_metadata(body: &mut Value, payload: &Value) {
    if payload["locations"].is_array() {
        body["locations"] = payload["locations"].clone();
    }
    if let Some(name) = payload["name"]
        .as_str()
        .or_else(|| payload["tool"].as_str())
    {
        body["name"] = json!(name);
    }
    if let Some(
        kind @ ("read" | "edit" | "delete" | "move" | "search" | "execute" | "think" | "fetch"
        | "switch_mode" | "other"),
    ) = payload["kind"].as_str()
    {
        body["kind"] = json!(kind);
    }
}

fn tool_content(value: &Value) -> Option<Value> {
    match value["type"].as_str()? {
        "content" | "diff" | "terminal" | "session" => Some(value.clone()),
        _ if block(value) => Some(json!({"type":"content","content":value})),
        _ => None,
    }
}

fn block(value: &Value) -> bool {
    match value["type"].as_str() {
        Some("text") => value["text"].is_string(),
        Some("image" | "audio") => value["data"].is_string() && value["mimeType"].is_string(),
        Some("resource") => value["resource"]["uri"].is_string(),
        Some("resource_link") => value["name"].is_string() && value["uri"].is_string(),
        _ => false,
    }
}
