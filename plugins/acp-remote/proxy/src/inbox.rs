use std::collections::VecDeque;
use std::io;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader, Lines};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::turn::{self, Events};

const MAX_FRAMES: usize = 1024;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
struct Backlog {
    frames: VecDeque<(usize, Value)>,
    bytes: usize,
    missed: usize,
}

impl Backlog {
    fn push(&mut self, line: &str) {
        let Ok(frame) = serde_json::from_str(line) else {
            return;
        };
        self.bytes += line.len();
        self.frames.push_back((line.len(), frame));
        while self.bytes > MAX_BYTES || self.frames.len() > MAX_FRAMES {
            let Some((size, _)) = self.frames.pop_front() else {
                break;
            };
            self.bytes -= size;
            self.missed += 1;
        }
    }
}

type Reader<R> = Lines<BufReader<R>>;
struct Idle<R> {
    stop: oneshot::Sender<()>,
    task: JoinHandle<(Reader<R>, Backlog)>,
}

pub struct Inbox<R = tokio::process::ChildStdout> {
    live: Option<Reader<R>>,
    idle: Option<Idle<R>>,
}

impl<R: AsyncRead + Unpin + Send + 'static> Inbox<R> {
    pub fn new(reader: R) -> Self {
        Self {
            live: Some(BufReader::new(reader).lines()),
            idle: None,
        }
    }

    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        let reader = self
            .live
            .as_mut()
            .ok_or_else(|| io::Error::other("Inactive stream"))?;
        reader.next_line().await
    }

    pub fn park(&mut self) {
        let Some(mut reader) = self.live.take() else {
            return;
        };
        let (stop, mut end) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut backlog = Backlog::default();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut end => break,
                    line = reader.next_line() => match line {
                        Ok(Some(line)) => backlog.push(&line),
                        _ => break,
                    },
                }
            }
            (reader, backlog)
        });
        self.idle = Some(Idle { stop, task });
    }

    pub async fn wake(&mut self, tx: &Events) -> Vec<Value> {
        let Some(idle) = self.idle.take() else {
            return Vec::new();
        };
        let _ = idle.stop.send(());
        let Ok((reader, backlog)) = idle.task.await else {
            return Vec::new();
        };
        self.live = Some(reader);
        if backlog.missed != 0 {
            turn::activity(
                tx,
                "stream_gap",
                &json!({"missed":backlog.missed,"idle":true}),
            );
        }
        backlog.frames.into_iter().map(|(_, v)| v).collect()
    }
}

impl<R> Drop for Inbox<R> {
    fn drop(&mut self) {
        if let Some(idle) = self.idle.take() {
            idle.task.abort();
        }
    }
}
