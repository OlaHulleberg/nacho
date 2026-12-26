use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::http::{HeaderValue, StatusCode};
use serde_json::Value;
use tokio::sync::watch;

pub(crate) const RUN_COMMAND: &str = "run_command";
pub(crate) const WATCH_COMMAND: &str = "watch_command";
pub(crate) const MCP_FOREGROUND_CUTOFF: Duration = Duration::from_secs(120);
pub(crate) const MCP_BACKGROUND_TIMEOUT: Duration = Duration::from_secs(720);
pub(crate) const WATCH_DEFAULT_MS: u64 = 30_000;
pub(crate) const WATCH_MAX_MS: u64 = 60_000;
pub(crate) const JOB_TTL: Duration = Duration::from_secs(600);
const MAX_JOBS: usize = 128;

#[derive(Clone, Default)]
pub(crate) struct CommandJobs(Arc<StdMutex<HashMap<String, Arc<CommandJob>>>>);

pub(crate) struct CommandJob {
    pub id: String,
    owner_session_id: String,
    pub label: String,
    pub started: Instant,
    pub state: watch::Sender<JobState>,
}

#[derive(Clone)]
pub(crate) enum JobState {
    Running,
    Finished {
        outcome: UpstreamOutcome,
        elapsed_ms: u64,
        finished_at: Instant,
    },
}

#[derive(Clone)]
pub(crate) enum UpstreamOutcome {
    Reply(UpstreamReply),
    Transport(String),
}

#[derive(Clone)]
pub(crate) struct UpstreamReply {
    pub status: StatusCode,
    pub content_type: HeaderValue,
    pub body: Bytes,
}

impl CommandJobs {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<CommandJob>>> {
        self.0.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub fn create(
        &self,
        owner_session_id: String,
        label: String,
    ) -> Result<Arc<CommandJob>, String> {
        self.reap(Instant::now());
        let id = format!("cmd-{:.16}", crate::state::random_hex_secret()?);
        let job = Arc::new(CommandJob {
            id,
            owner_session_id,
            label,
            started: Instant::now(),
            state: watch::Sender::new(JobState::Running),
        });
        self.lock().insert(job.id.clone(), job.clone());
        Ok(job)
    }

    pub fn lookup(&self, owner_session_id: &str, id: &str) -> Option<Arc<CommandJob>> {
        self.reap(Instant::now());
        self.lock()
            .get(id)
            .filter(|job| job.owner_session_id == owner_session_id)
            .cloned()
    }

    pub fn remove(&self, id: &str) {
        self.lock().remove(id);
    }

    pub fn remove_session(&self, owner_session_id: &str) {
        self.lock()
            .retain(|_, job| job.owner_session_id != owner_session_id);
    }

    pub fn has_running(&self) -> bool {
        self.lock()
            .values()
            .any(|job| matches!(*job.state.borrow(), JobState::Running))
    }

    pub fn reap(&self, now: Instant) {
        let mut jobs = self.lock();
        let over_capacity = jobs.len() > MAX_JOBS;
        let mut terminal = Vec::new();
        jobs.retain(|id, job| match *job.state.borrow() {
            JobState::Running => true,
            JobState::Finished { finished_at, .. } => {
                if now.duration_since(finished_at) > JOB_TTL {
                    return false;
                }
                if over_capacity {
                    terminal.push((finished_at, id.clone()));
                }
                true
            }
        });
        if jobs.len() > MAX_JOBS {
            terminal.sort_unstable();
            for (_, id) in terminal.into_iter().take(jobs.len() - MAX_JOBS) {
                jobs.remove(&id);
            }
        }
    }
}

impl CommandJob {
    pub fn finish(&self, outcome: UpstreamOutcome) {
        let finished_at = Instant::now();
        self.state.send_replace(JobState::Finished {
            outcome,
            finished_at,
            elapsed_ms: finished_at.duration_since(self.started).as_millis() as u64,
        });
    }
}

pub(crate) async fn wait_for_finish(mut rx: watch::Receiver<JobState>, wait_ms: u64) -> JobState {
    if wait_ms > 0 {
        tokio::select! {
            biased;
            _ = rx.wait_for(|state| matches!(state, JobState::Finished { .. })) => {},
            _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {},
        }
    }
    rx.borrow().clone()
}

pub(crate) fn label_arguments(arguments: &Value) -> String {
    if let Some(label) = arguments["description"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return label.to_owned();
    }
    arguments["command"]
        .as_str()
        .and_then(|cmd| cmd.lines().next())
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|line| !line.is_empty())
        .map(|line| line.chars().take(80).collect())
        .unwrap_or_else(|| RUN_COMMAND.to_owned())
}
