mod account;
mod approvals;
mod http;
mod pairing;
mod stream;
#[cfg(test)]
mod tests;

use nacho_contracts::{
    agent::{RunTurnReq, SteerReq, SteerRes},
    llm::{ImageAttachment, ModelConfig},
    providers::ResolveModelReq,
    services,
    session::{CreateSessionReq, GetEventsRes, SessionEvent, SessionMeta, SetArchivedReq},
    tools::{CancelTurnReq, TurnStatusRes},
};
use reqwest::{Method, Url};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub origin: String,
    pub token: String,
}

#[derive(Clone)]
pub struct Client {
    origin: Url,
    http: reqwest::Client,
}

#[derive(Clone, Debug)]
pub struct Thread {
    pub id: String,
    pub title: String,
    pub archived: bool,
    pub running: bool,
    pub model: Option<ResolveModelReq>,
}

#[derive(Debug)]
pub struct Error(&'static str);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Error {}

type Result<T> = std::result::Result<T, Error>;

const INVALID_RESPONSE: Error = Error("Invalid response from Nacho Cloud.");

fn validate_message(text: &str, images: &[ImageAttachment]) -> Result<()> {
    use nacho_contracts::file_store::{
        INLINE_IMAGE_MIMES, MAX_INLINE_IMAGE_BYTES, MAX_INLINE_IMAGES,
    };
    if text.trim().is_empty() && images.is_empty() {
        return Err(Error("Add a message or an image."));
    }
    if images.len() > MAX_INLINE_IMAGES {
        return Err(Error("Too many images in one message."));
    }
    for image in images {
        if !(1..=MAX_INLINE_IMAGE_BYTES).contains(&image.size_bytes)
            || !INLINE_IMAGE_MIMES.contains(&image.mime_type.as_str())
            || image.data_base64.len() as u64 != image.size_bytes.div_ceil(3) * 4
        {
            return Err(Error("Invalid or oversized image attachment."));
        }
    }
    Ok(())
}

impl Client {
    pub fn new(credentials: Credentials) -> Result<Self> {
        Ok(Self {
            origin: http::origin(&credentials.origin)?,
            http: http::transport(Some(&credentials.token))?,
        })
    }

    pub async fn threads(&self) -> Result<Vec<Thread>> {
        account::threads(self).await
    }

    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        account::models(self).await
    }

    pub async fn events(&self, id: &str, mut after: u64) -> Result<Vec<SessionEvent>> {
        const LIMIT: usize = 128;
        let mut events = Vec::new();
        loop {
            let req = self
                .session(Method::GET, id, &["events"])?
                .query(&[("after_seq", after), ("limit", LIMIT as u64)]);
            let page: GetEventsRes = http::json(req).await?;
            let count = page.events.len();
            for event in page.events {
                if event.session_id != id || event.seq <= after {
                    return Err(INVALID_RESPONSE);
                }
                after = event.seq;
                events.push(event);
            }
            if count < LIMIT {
                return Ok(events);
            }
        }
    }

    pub async fn create(&self, title: &str) -> Result<String> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|_| Error("Could not generate a thread ID."))?;
        let id = format!("thread-{:032x}", u128::from_be_bytes(bytes));
        let input = CreateSessionReq {
            id: id.clone(),
            title: title.into(),
        };
        let meta: SessionMeta = self
            .service(&id, services::SESSION, "create_session", &input)
            .await?;
        if meta.id != id {
            return Err(INVALID_RESPONSE);
        }
        Ok(id)
    }

    pub async fn archive(&self, id: &str, archived: bool) -> Result<()> {
        let input = SetArchivedReq {
            id: id.into(),
            archived,
        };
        let meta: SessionMeta = self
            .service(id, services::SESSION, "set_archived", &input)
            .await?;
        if meta.id != id || meta.archived != archived {
            return Err(INVALID_RESPONSE);
        }
        Ok(())
    }

    pub async fn status(&self, id: &str) -> Result<TurnStatusRes> {
        let req = self.session(Method::GET, id, &["turn", "status"])?;
        let status: TurnStatusRes = http::json(req).await?;
        if status.session_id != id {
            return Err(INVALID_RESPONSE);
        }
        Ok(status)
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        let input = CancelTurnReq {
            session_id: id.into(),
        };
        self.service(id, services::LOOP, "cancel_turn", &input)
            .await
    }

    pub async fn steer(&self, id: &str, text: &str) -> Result<()> {
        self.steer_with_images(id, text, vec![]).await
    }

    pub async fn steer_with_images(
        &self,
        id: &str,
        text: &str,
        images: Vec<ImageAttachment>,
    ) -> Result<()> {
        validate_message(text, &images)?;
        let input = SteerReq {
            session_id: id.into(),
            content: text.into(),
            visible: true,
            automation: None,
            images,
            audio: vec![],
            attachments: vec![],
        };
        let _: SteerRes = self.service(id, services::LOOP, "steer", &input).await?;
        Ok(())
    }

    pub async fn stream(&self, id: &str, on_delta: impl FnMut(String) + Send) -> Result<()> {
        let req = self.session(Method::GET, id, &["turn", "stream"])?;
        stream::read(req, id, true, on_delta).await
    }

    pub async fn send(
        &self,
        id: &str,
        message: (&str, Vec<ImageAttachment>),
        model: &ModelConfig,
        on_delta: impl FnMut(String) + Send,
    ) -> Result<()> {
        let (text, images) = message;
        validate_message(text, &images)?;
        let turn = RunTurnReq {
            session_id: id.into(),
            prompt: text.into(),
            model_config: ModelConfig {
                api_key: None,
                ..model.clone()
            },
            max_steps: 200,
            step_budget: None,
            supports_vision: (!images.is_empty()).then_some(true),
            supports_audio: None,
            context_window: None,
            images,
            audio: vec![],
            attachments: vec![],
            automation: None,
            agent: None,
        };
        let req = self
            .session(Method::POST, id, &["turn", "stream"])?
            .json(&turn);
        stream::read(req, id, false, on_delta).await
    }
}
