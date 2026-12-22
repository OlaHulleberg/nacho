use std::sync::{Arc, Mutex};
use std::time::Duration;

use nacho_contracts::llm::AudioAttachment;
use nacho_contracts::voice::{VoicePhase, VoiceProgress, VoiceRequest};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

use crate::{model, recognize};

struct Job {
    id: String,
    phase: watch::Receiver<VoicePhase>,
    task: JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Jobs {
    current: Arc<Mutex<Option<Job>>>,
    cpu: Arc<Semaphore>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            current: Arc::default(),
            cpu: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Jobs {
    pub fn clear(&self) {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }

    pub fn handle(&self, req: VoiceRequest) -> Result<VoiceProgress, String> {
        match req {
            VoiceRequest::Start { clip } => self.start(clip),
            VoiceRequest::Poll { id } => self.read(id, false),
            VoiceRequest::Cancel { id } => self.read(id, true),
        }
    }

    fn start(&self, clip: AudioAttachment) -> Result<VoiceProgress, String> {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|job| !job.task.is_finished()) {
            return Err("Another recording is being transcribed.".into());
        }
        let samples = recognize::decode(clip)?;
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
        let id = format!("{:032x}", u128::from_le_bytes(bytes));
        let (tx, phase) = watch::channel(VoicePhase::Preparing);
        let cpu = self.cpu.clone();
        let task = tokio::spawn(async move {
            let state = match run(samples, &tx, cpu).await {
                Ok(text) => VoicePhase::Complete { text },
                Err(message) => VoicePhase::Failed { message },
            };
            tx.send_replace(state);
        });
        *current = Some(Job {
            id: id.clone(),
            task,
            phase,
        });
        self.expire(id.clone());
        Ok(VoiceProgress {
            id,
            state: VoicePhase::Preparing,
        })
    }

    fn read(&self, id: String, cancel: bool) -> Result<VoiceProgress, String> {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let job = current
            .as_ref()
            .filter(|j| j.id == id)
            .ok_or("Voice session expired.")?;
        let state = job.phase.borrow().clone();
        if cancel
            || matches!(
                state,
                VoicePhase::Complete { .. } | VoicePhase::Failed { .. }
            )
        {
            current.take();
        }
        Ok(VoiceProgress { id, state })
    }

    fn expire(&self, id: String) {
        let weak = Arc::downgrade(&self.current);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(600)).await;
            if let Some(slot) = weak.upgrade() {
                let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|job| job.id == id) {
                    slot.take();
                }
            }
        });
    }
}

async fn run(
    samples: Vec<f32>,
    tx: &watch::Sender<VoicePhase>,
    cpu: Arc<Semaphore>,
) -> Result<String, String> {
    let path = model::prepare(tx).await?;
    tx.send_replace(VoicePhase::Transcribing);
    let permit = cpu.acquire_owned().await.map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        recognize::transcribe(&path, &samples)
    })
    .await
    .map_err(|e| e.to_string())?
}
