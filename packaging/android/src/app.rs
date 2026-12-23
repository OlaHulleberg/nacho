mod account;
mod approval;
mod controls;
mod conversation;
mod ime;
mod library;
mod pairing;
mod thread;

use crate::feed::{Feed, Phase};
use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme, ThemeMode,
    input::{InputEvent, TextareaState},
};
use nacho_contracts::llm::{ImageAttachment, ModelConfig};
use nacho_mobile_client::{Client, Credentials, Thread};
use std::path::PathBuf;
use tokio::{runtime::Runtime, task::AbortHandle};

pub fn open(cx: &mut App, storage: Option<PathBuf>) {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    else {
        log::error!("Could not start networking");
        return;
    };
    gpui_component::init(cx);
    Theme::change(ThemeMode::Dark, None, cx);
    let opening = cx.open_window(WindowOptions::default(), move |window, cx| {
        let view = cx.new(|cx| Shell::new(runtime, storage, window, cx));
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |_| {
        if opening.await.is_err() {
            log::error!("Could not open the Android window");
        }
    })
    .detach();
    cx.activate(true);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Welcome,
    Threads,
    Create,
    Chat,
    Models,
    SignOut,
    Review,
}

#[derive(Default)]
struct Directory {
    client: Option<Client>,
    origin: String,
    threads: Vec<Thread>,
    archived: bool,
    recover: std::collections::HashMap<String, Draft>,
}

#[derive(Default)]
struct Conversation {
    models: Vec<ModelConfig>,
    selected: Option<usize>,
    thread: Option<Thread>,
    feed: Feed,
    scroll: ScrollHandle,
    photo: Option<ImageAttachment>,
    reader: Option<AbortHandle>,
    sending: bool,
}

struct Draft {
    text: String,
    photo: Option<ImageAttachment>,
}

struct Shell {
    runtime: Runtime,
    storage: Option<PathBuf>,
    page: Page,
    pairing: Option<(String, String)>,
    account: Directory,
    room: Conversation,
    editor: Entity<TextareaState>,
    _typing: Subscription,
    _insets: Task<()>,
    busy: Option<&'static str>,
    error: Option<String>,
    jobs: Vec<AbortHandle>,
    epoch: u64,
}

impl Shell {
    fn new(
        runtime: Runtime,
        storage: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (editor, typing) = Self::input(window, cx);
        let mut shell = Self {
            runtime,
            storage,
            page: Page::Welcome,
            pairing: None,
            account: Directory::default(),
            room: Conversation::default(),
            editor,
            _typing: typing,
            _insets: ime::observe(cx),
            busy: None,
            error: None,
            jobs: vec![],
            epoch: 0,
        };
        shell.restore(cx);
        shell
    }

    fn input(window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, Subscription) {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder("Write a message")
        });
        let typing = cx.subscribe_in(&input, window, |_, _, event, _, cx| match event {
            InputEvent::Focus => gpui_mobile::show_keyboard(),
            InputEvent::Blur => gpui_mobile::hide_keyboard(),
            _ => cx.notify(),
        });
        (input, typing)
    }

    fn reset(&mut self) {
        self.epoch += 1;
        for job in self.jobs.drain(..) {
            job.abort();
        }
        self.room = Conversation::default();
        self.busy = None;
        self.error = None;
        self.pairing = None;
    }

    fn request<T: Send + 'static>(
        &mut self,
        label: &'static str,
        task: impl Future<Output = Result<T, nacho_mobile_client::Error>> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.error = None;
        self.busy = Some(label);
        let epoch = self.epoch;
        self.jobs.retain(|job| !job.is_finished());
        let job = self.runtime.spawn(task);
        self.jobs.push(job.abort_handle());
        cx.spawn(async move |view, cx| {
            let result = job.await;
            let _ = view.update(cx, |this, cx| {
                if this.epoch != epoch {
                    return;
                }
                this.busy = None;
                match result {
                    Ok(Ok(data)) => done(this, data, cx),
                    Ok(Err(e)) => this.error = Some(e.to_string()),
                    Err(_) => {
                        this.error = Some("Cloud request interrupted. Refresh to retry.".into())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        gpui_mobile::hide_keyboard();
        match self.page {
            Page::Chat | Page::Create => {
                (self.editor, self._typing) = Self::input(window, cx);
                self.library(cx);
            }
            Page::SignOut => self.page = Page::Threads,
            Page::Models | Page::Review => self.page = Page::Chat,
            Page::Welcome => self.pairing = None,
            Page::Threads => self.account.archived = false,
        }
        cx.notify();
    }
}
