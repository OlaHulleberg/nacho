use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::agent::{SystemPromptPayload, SystemPromptSection};
use serde_json::Value;

use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::system_prompt::{self, BASE_PROMPT};

#[derive(Default)]
struct HookHost {
    sections: Vec<(&'static str, &'static str)>,
    fail: bool,
    emits: AtomicUsize,
}

impl Host for HookHost {
    fn call<'a>(&'a self, _: &'a str, _: &'a str, _: Value) -> HostFuture<'a, Result<Value, HostError>> {
        Box::pin(async { Ok(Value::Null) })
    }

    fn emit<'a>(&'a self, _: &'a str, _: Value) -> HostFuture<'a, Result<(), HostError>> {
        Box::pin(async { Ok(()) })
    }

    fn emit_intercept<'a>(
        &'a self,
        _topic: &'a str,
        data: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        self.emits.fetch_add(1, Ordering::SeqCst);
        let result = if self.fail {
            Err(HostError::new("boom", "interceptor failed"))
        } else {
            decode::<SystemPromptPayload>(data).and_then(|mut payload| {
                for (plugin_id, text) in &self.sections {
                    payload.sections.push(SystemPromptSection {
                        plugin_id: (*plugin_id).to_owned(),
                        text: (*text).to_owned(),
                    });
                }
                encode(&payload)
            })
        };
        Box::pin(async move { result })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let waker = std::task::Waker::noop();
    let mut context = std::task::Context::from_waker(waker);
    let mut future = std::pin::pin!(future);
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

#[test]
fn base_prompt_has_no_tool_list_or_git_state() {
    assert!(!BASE_PROMPT.contains("Available tools"));
    assert!(!BASE_PROMPT.contains("Git branch"));
    assert!(!BASE_PROMPT.contains("files changed"));
    assert!(!BASE_PROMPT.contains("run_command"));
}

#[test]
fn no_contributors_leaves_the_base_prompt() {
    let host = HookHost::default();
    assert_eq!(block_on(system_prompt::build(&host, "s1")), BASE_PROMPT);
    assert_eq!(host.emits.load(Ordering::SeqCst), 1);
}

#[test]
fn sections_are_trimmed_and_joined_with_a_newline_skipping_empty_ones() {
    let host = HookHost {
        sections: vec![("a", "  Section A  "), ("b", "  \n "), ("c", "Section B")],
        ..HookHost::default()
    };
    assert_eq!(
        block_on(system_prompt::build(&host, "s1")),
        format!("{BASE_PROMPT}\nSection A\nSection B")
    );
}

#[test]
fn a_failing_interceptor_falls_back_to_the_base_prompt() {
    let host = HookHost {
        fail: true,
        ..HookHost::default()
    };
    assert_eq!(block_on(system_prompt::build(&host, "s1")), BASE_PROMPT);
}
