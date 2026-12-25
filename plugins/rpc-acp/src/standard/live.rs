use super::{AcpConnection, Active, Result};
use serde_json::{Value, json};

#[derive(Default)]
pub(super) struct Draft {
    sent: String,
    message: u64,
    changed: bool,
    lagged: bool,
}

impl Active {
    fn message_id(&self) -> String {
        format!("draft-{}-{}", self.generation, self.draft.message)
    }

    fn delta(&mut self, data: &Value) -> Option<Value> {
        if self.draft.lagged || self.draft.changed {
            return None;
        }
        let text = if let Some(snapshot) = data["text"].as_str() {
            let Some(suffix) = snapshot.strip_prefix(&self.draft.sent) else {
                self.draft.changed = true;
                return None;
            };
            suffix
        } else {
            data["delta"].as_str()?
        };
        if text.is_empty() {
            return None;
        }
        self.draft.sent.push_str(text);
        Some(json!({
            "sessionUpdate":"agent_message_chunk","messageId":self.message_id(),
            "content":{"type":"text","text":text}
        }))
    }

    fn commit(&mut self, chunks: &mut Vec<Value>, notices: bool) {
        let prefix = std::mem::take(&mut self.draft.sent);
        let id = self.message_id();
        self.draft.message += 1;
        self.draft.changed = false;
        if prefix.is_empty() {
            return;
        }
        let suffix = chunks
            .first()
            .and_then(|c| c["content"]["text"].as_str())
            .and_then(|text| text.strip_prefix(&prefix))
            .map(str::to_owned);
        if let Some(text) = suffix {
            if text.is_empty() {
                chunks.remove(0);
            } else {
                chunks[0]["content"]["text"] = json!(text);
            }
            for chunk in chunks {
                chunk["messageId"] = json!(id);
            }
            return;
        }
        for chunk in chunks.iter_mut() {
            chunk["_meta"] = json!({"nacho/replacesMessageId":id});
        }
        if notices {
            chunks.insert(0,json!({
                "sessionUpdate":"notice","severity":"info","title":"The preceding draft was revised.",
                "_meta":{"nacho/replacesMessageId":id}
            }));
        }
    }
}

impl AcpConnection {
    pub(super) async fn delta(&self, session: &str, data: &Value) -> Result<()> {
        let chunk = self
            .state()
            .active
            .get_mut(session)
            .and_then(|a| a.delta(data));
        if let Some(chunk) = chunk {
            self.update(session, chunk).await?;
        }
        Ok(())
    }

    pub(super) async fn update(&self, session: &str, update: Value) -> Result<()> {
        self.send(json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":session,"update":update}}))
            .await
    }

    pub(super) fn lagged(&self, session: &str) {
        if let Some(a) = self.state().active.get_mut(session) {
            a.draft.lagged = true;
        }
    }

    pub(super) fn commit_draft(&self, session: &str, chunks: &mut Vec<Value>) {
        let mut state = self.state();
        let notices = state
            .capabilities
            .as_ref()
            .is_some_and(|c| c["session"]["notices"].is_object());
        if let Some(a) = state.active.get_mut(session) {
            a.commit(chunks, notices);
        }
    }
}
