use nacho_contracts::{
    llm::{ImageAttachment, ModelConfig},
    session::SessionEvent,
};
use nacho_mobile_client::{Client, Error};
use tokio::{
    sync::mpsc::UnboundedSender,
    time::{Duration, sleep},
};

pub struct Message {
    pub text: String,
    pub model: ModelConfig,
    pub photos: Vec<ImageAttachment>,
}

pub enum Update {
    History(Vec<SessionEvent>),
    Approvals(Vec<nacho_contracts::decision::DecisionRecord>),
    Started,
    Delta(String),
    Reconnecting,
    Finished(Option<String>),
    Offline(String),
}

#[derive(Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Loading,
    Ready,
    Running,
    Reconnecting,
    Offline,
}

#[derive(Default)]
pub struct Feed {
    pub history: Vec<SessionEvent>,
    pub draft: String,
    pub outgoing: Option<String>,
    pub phase: Phase,
    pub approvals: Vec<nacho_contracts::decision::DecisionRecord>,
}

impl Feed {
    pub fn cursor(&self) -> u64 {
        self.history.last().map_or(0, |e| e.seq)
    }

    pub fn apply(&mut self, update: Update) -> Option<String> {
        match update {
            Update::History(events) => self.history.extend(events),
            Update::Approvals(records) => self.approvals = records,
            Update::Started => {
                self.phase = Phase::Running;
                self.draft.clear();
            }
            Update::Delta(text) => self.draft.push_str(&text),
            Update::Reconnecting => self.phase = Phase::Reconnecting,
            Update::Finished(error) => {
                self.phase = Phase::Ready;
                self.draft.clear();
                self.outgoing = None;
                return error;
            }
            Update::Offline(error) => {
                self.phase = Phase::Offline;
                return Some(error);
            }
        }
        None
    }
}

struct Connection {
    client: Client,
    id: String,
    cursor: u64,
    tx: UnboundedSender<Update>,
}

impl Connection {
    async fn refresh(&mut self) -> Result<bool, Error> {
        let running = self.client.status(&self.id).await?.running;
        let events = self.client.events(&self.id, self.cursor).await?;
        if let Some(last) = events.last() {
            self.cursor = last.seq;
            let _ = self.tx.send(Update::History(events));
        }
        if !running {
            self.approvals().await;
        }
        Ok(running)
    }

    async fn approvals(&self) {
        if let Ok(Ok(records)) =
            tokio::time::timeout(Duration::from_secs(5), self.client.approvals(&self.id)).await
        {
            let _ = self.tx.send(Update::Approvals(records));
        }
    }

    async fn stream(&self, message: Option<Message>) -> Result<(), Error> {
        tokio::select! {
            result = self.run(message) => result,
            () = async { loop {
                sleep(Duration::from_secs(8)).await;
                self.approvals().await;
            }} => unreachable!(),
        }
    }

    async fn run(&self, message: Option<Message>) -> Result<(), Error> {
        let _ = self.tx.send(Update::Started);
        let push = |text| {
            let _ = self.tx.send(Update::Delta(text));
        };
        if let Some(message) = message {
            self.client
                .send(
                    &self.id,
                    (&message.text, message.photos),
                    &message.model,
                    push,
                )
                .await
        } else {
            self.client.stream(&self.id, push).await
        }
    }

    async fn follow(&mut self, message: Option<Message>) -> Update {
        let mut error = if message.is_some() {
            self.stream(message).await.err()
        } else {
            None
        };
        let mut failures = 0u32;
        loop {
            if failures > 0 || error.is_some() {
                let _ = self.tx.send(Update::Reconnecting);
                sleep(Duration::from_secs(1 << failures.min(3))).await;
            }
            match self.refresh().await {
                Ok(false) => return Update::Finished(error.map(|e| e.to_string())),
                Ok(true) => {
                    if failures >= 4 {
                        return Update::Offline(
                            "Could not rejoin this turn. Tap Refresh to retry.".into(),
                        );
                    }
                    error = self.stream(None).await.err();
                }
                Err(e) if failures >= 4 => return Update::Offline(e.to_string()),
                Err(_) => {}
            }
            failures += 1;
        }
    }
}

pub async fn follow(
    client: Client,
    id: String,
    cursor: u64,
    message: Option<Message>,
    tx: UnboundedSender<Update>,
) {
    let mut conn = Connection {
        client,
        id,
        cursor,
        tx,
    };
    let result = conn.follow(message).await;
    let _ = conn.tx.send(result);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_replaces_partial_draft_and_keeps_cursor() {
        let mut feed = Feed::default();
        feed.apply(Update::History(vec![SessionEvent {
            seq: 7,
            session_id: "a".into(),
            kind: "test".into(),
            payload: serde_json::Value::Null,
        }]));
        feed.apply(Update::Started);
        feed.apply(Update::Delta("hel".into()));
        feed.apply(Update::Reconnecting);
        feed.apply(Update::Started);
        feed.apply(Update::Delta("hello".into()));
        assert_eq!(feed.draft, "hello");
        feed.apply(Update::Finished(None));
        assert_eq!(feed.cursor(), 7);
        assert!(feed.draft.is_empty());
        assert!(feed.phase == Phase::Ready);
    }
}
