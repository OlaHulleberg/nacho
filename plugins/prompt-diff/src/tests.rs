#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use nacho_contracts::agent::{
    PreModelPayload, PreModelPhase, SystemPromptPayload, SystemPromptSection,
};
use nacho_contracts::storage::{KvBatchOp, KvGetReq, KvGetRes};
use nacho_contracts::{services, topics};
use nacho_kernel::PluginInstance;
use serde_json::Value;

use crate::diff;
use crate::handler::{self, LastSent};
use crate::host::{Host, HostError, HostFuture, decode, encode};
use crate::manifest::{ID, PROVIDES, REQUIRES};
use crate::native::PromptDiffNativePlugin;

#[derive(Default)]
struct FakeHost {
    kv: Mutex<BTreeMap<(String, String), (Value, u64)>>,
    sections: Mutex<Vec<SystemPromptSection>>,
    system_prompt_emits: AtomicUsize,
    storage_writes: AtomicUsize,
    storage_reads: AtomicUsize,
}

impl FakeHost {
    fn set_last(&self, session_id: &str, prompt: &str, version: u64) {
        let value = encode(&LastSent {
            prompt: prompt.to_owned(),
        })
        .unwrap();
        self.kv
            .lock()
            .unwrap()
            .insert((handler::NAMESPACE.to_owned(), handler::state_key(session_id)), (value, version));
    }

    fn set_sections(&self, sections: Vec<SystemPromptSection>) {
        *self.sections.lock().unwrap() = sections;
    }

    fn handle(&self, service: &str, method: &str, input: Value) -> Result<Value, HostError> {
        match (service, method) {
            (services::STORAGE, "kv_get") => {
                self.storage_reads.fetch_add(1, Ordering::SeqCst);
                let req: KvGetReq = decode(input)?;
                let (value, version) = self
                    .kv
                    .lock()
                    .unwrap()
                    .get(&(req.namespace, req.key))
                    .map_or((None, 0), |(v, ver)| (Some(v.clone()), *ver));
                encode(&KvGetRes { value, version })
            }
            (services::STORAGE, "kv_put" | "kv_batch" | "kv_delete") => {
                self.storage_writes.fetch_add(1, Ordering::SeqCst);
                Err(HostError::new("forbidden", "prompt-diff must not write storage directly"))
            }
            _ => Err(HostError::new("unknown", format!("{service}.{method}"))),
        }
    }
}

impl Host for FakeHost {
    fn call<'a>(
        &'a self,
        service: &'a str,
        method: &'a str,
        input: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let res = self.handle(service, method, input);
        Box::pin(async move { res })
    }

    fn emit_intercept<'a>(
        &'a self,
        topic: &'a str,
        data: Value,
    ) -> HostFuture<'a, Result<Value, HostError>> {
        let out = if topic == topics::AGENT_SYSTEM_PROMPT {
            self.system_prompt_emits.fetch_add(1, Ordering::SeqCst);
            let mut payload: SystemPromptPayload = decode(data).unwrap();
            payload.sections.extend(self.sections.lock().unwrap().clone());
            encode(&payload)
        } else {
            Ok(data)
        };
        Box::pin(async move { out })
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(value) = future.as_mut().poll(&mut context) {
            return value;
        }
    }
}

fn pre_model_payload(
    phase: PreModelPhase,
    head: Option<&str>,
    base: Option<&str>,
) -> PreModelPayload {
    PreModelPayload {
        session_id: "s1".to_owned(),
        turn_id: 1,
        step: 2,
        phase,
        head_system_prompt: head.map(str::to_owned),
        base_system_prompt: base.map(str::to_owned),
        append: Vec::new(),
        kv_ops: Vec::new(),
    }
}

fn run_hook(host: &FakeHost, payload: PreModelPayload) -> PreModelPayload {
    let raw = encode(&payload).unwrap();
    let out = block_on(handler::on_pre_model(host, raw)).unwrap();
    decode(out).unwrap()
}

#[test]
fn manifest_is_stable() {
    let plugin = PromptDiffNativePlugin::default();
    let manifest = plugin.describe();
    assert_eq!(manifest.id, ID);
    assert_eq!(manifest.version, "0.1.0");
    assert_eq!(manifest.provides, PROVIDES.to_vec());
    assert_eq!(manifest.requires, REQUIRES.to_vec());
}

#[test]
fn before_finish_is_ignored_without_emitting_or_reading_storage() {
    let host = FakeHost::default();
    host.set_sections(vec![SystemPromptSection {
        plugin_id: "nacho.projects".to_owned(),
        text: "Active project: demo at /work/demo. Git branch: feat.".to_owned(),
    }]);
    let out = run_hook(
        &host,
        pre_model_payload(
            PreModelPhase::BeforeFinish,
            Some("Base\nActive project: demo at /work/demo. Git branch: main."),
            Some("Base"),
        ),
    );
    assert!(out.append.is_empty());
    assert!(out.kv_ops.is_empty());
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 0);
    assert_eq!(host.storage_reads.load(Ordering::SeqCst), 0);
    assert_eq!(host.storage_writes.load(Ordering::SeqCst), 0);
}

#[test]
fn missing_head_system_prompt_is_noop() {
    let host = FakeHost::default();
    let out = run_hook(&host, pre_model_payload(PreModelPhase::BeforeStep, None, None));
    assert!(out.append.is_empty());
    assert!(out.kv_ops.is_empty());
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 0);
    assert_eq!(host.storage_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn unchanged_prompt_is_noop() {
    let host = FakeHost::default();
    host.set_sections(vec![SystemPromptSection {
        plugin_id: "nacho.projects".to_owned(),
        text: "Active project: demo at /work/demo.".to_owned(),
    }]);
    let head = "Base\nActive project: demo at /work/demo.";
    let out = run_hook(
        &host,
        pre_model_payload(PreModelPhase::BeforeStep, Some(head), Some("Base")),
    );
    assert!(out.append.is_empty());
    assert!(out.kv_ops.is_empty());
    assert_eq!(host.system_prompt_emits.load(Ordering::SeqCst), 1);
    assert_eq!(host.storage_reads.load(Ordering::SeqCst), 1);
    assert_eq!(host.storage_writes.load(Ordering::SeqCst), 0);
}

const BASE_PROMPT: &str = "You are Nacho, an autonomous coding agent. Inspect the project before changing it, prefer edit_file for surgical changes, and use run_command to verify your work. Available tools: read_file, write_file, edit_file, run_command.";

#[test]
fn changed_prompt_appends_hidden_diff_and_cas_kv_op_without_direct_writes() {
    let host = FakeHost::default();
    host.set_sections(vec![SystemPromptSection {
        plugin_id: "nacho.projects".to_owned(),
        text: "Active project: demo at /work/demo. Git branch: feat.".to_owned(),
    }]);
    let head = format!("{BASE_PROMPT}\nActive project: demo at /work/demo. Git branch: main.");
    let out = run_hook(
        &host,
        pre_model_payload(PreModelPhase::BeforeStep, Some(&head), Some(BASE_PROMPT)),
    );
    assert_eq!(host.storage_writes.load(Ordering::SeqCst), 0);
    assert_eq!(out.append.len(), 1);
    assert!(!out.append[0].visible);
    assert!(out.append[0].content.starts_with("[System context updated]\n"));
    assert!(out.append[0].content.contains("- Active project: demo at /work/demo. Git branch: main."));
    assert!(out.append[0].content.contains("+ Active project: demo at /work/demo. Git branch: feat."));

    assert_eq!(out.kv_ops.len(), 1);
    let KvBatchOp::Put {
        namespace,
        key,
        value,
        expected_version,
    } = &out.kv_ops[0]
    else {
        panic!("expected Put op");
    };
    assert_eq!(namespace, "prompt_diff");
    assert_eq!(key, "last/s1");
    assert_eq!(*expected_version, Some(0));
    let saved: LastSent = decode(value.clone()).unwrap();
    assert_eq!(
        saved.prompt,
        format!("{BASE_PROMPT}\nActive project: demo at /work/demo. Git branch: feat.")
    );
}

#[test]
fn stored_last_matching_current_is_noop() {
    let host = FakeHost::default();
    let current = "Base\nActive project: demo at /work/demo. Git branch: feat.";
    host.set_last("s1", current, 2);
    host.set_sections(vec![SystemPromptSection {
        plugin_id: "nacho.projects".to_owned(),
        text: "Active project: demo at /work/demo. Git branch: feat.".to_owned(),
    }]);
    let out = run_hook(
        &host,
        pre_model_payload(
            PreModelPhase::BeforeStep,
            Some("Base\nActive project: demo at /work/demo. Git branch: main."),
            Some("Base"),
        ),
    );
    assert!(out.append.is_empty());
    assert!(out.kv_ops.is_empty());
}

#[test]
fn sequential_change_diffs_against_stored_baseline_with_version() {
    let host = FakeHost::default();
    host.set_last("s1", &format!("{BASE_PROMPT}\nLine A\nBranch: feat-1"), 4);
    host.set_sections(vec![
        SystemPromptSection {
            plugin_id: "p1".to_owned(),
            text: "Line A".to_owned(),
        },
        SystemPromptSection {
            plugin_id: "p2".to_owned(),
            text: "Branch: feat-2".to_owned(),
        },
    ]);
    let head = format!("{BASE_PROMPT}\nLine A\nBranch: main");
    let out = run_hook(
        &host,
        pre_model_payload(PreModelPhase::BeforeStep, Some(&head), Some(BASE_PROMPT)),
    );
    assert_eq!(out.append.len(), 1);
    assert!(out.append[0].content.contains("- Branch: feat-1"));
    assert!(out.append[0].content.contains("+ Branch: feat-2"));
    assert!(!out.append[0].content.contains("Branch: main"));
    assert_eq!(out.kv_ops.len(), 1);
    let KvBatchOp::Put {
        expected_version, ..
    } = &out.kv_ops[0]
    else {
        panic!("expected Put op");
    };
    assert_eq!(*expected_version, Some(4));
}

#[test]
fn large_diff_falls_back_to_full_current_prompt() {
    let old = "aaaaaaaaaaaaaaaaaaaa\nbbbbbbbbbbbbbbbbbbbb\ncccccccccccccccccccc";
    let new = "x";
    let rendered = diff::format_update(old, new).unwrap();
    assert_eq!(rendered, "[System context updated]\nx");
}
