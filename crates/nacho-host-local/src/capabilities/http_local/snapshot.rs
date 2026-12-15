use super::*;
use std::collections::BTreeSet;

#[derive(serde::Deserialize)]
struct ExecDraft {
    #[serde(default)]
    text: String,
    #[serde(default)]
    backend: Option<String>,
}

#[derive(serde::Deserialize)]
pub(super) struct Snapshot {
    seq: u64,
    status: TurnStatusRes,
    #[serde(default)]
    drafts: BTreeMap<String, String>,
    #[serde(default)]
    exec_drafts: BTreeMap<String, ExecDraft>,
}

impl Snapshot {
    pub(super) async fn apply(
        self,
        ctx: &Context,
        tracker: &mut StreamTracker,
        replay: &Replay<'_>,
    ) -> Result<(), KernelError> {
        let root = &replay.request.session_id;
        if self.status.session_id != *root {
            return Err(KernelError::plugin("snapshot", "Unexpected session"));
        }
        let (_, cursor) = replay.read_until(ctx, root, Some(self.seq)).await?;
        tracker.cursors.insert(root.clone(), cursor);
        let sessions: BTreeSet<_> = tracker
            .drafts
            .keys()
            .chain(tracker.exec_drafts.keys())
            .chain(self.drafts.keys())
            .chain(self.exec_drafts.keys())
            .chain([root])
            .cloned()
            .collect();
        tracker.pending_status = None;
        tracker.pending_deltas.clear();
        tracker.pending_exec.clear();
        tracker.drafts = self.drafts;
        tracker.exec_drafts = self
            .exec_drafts
            .into_iter()
            .map(|(sid, draft)| (sid, (draft.text, draft.backend)))
            .collect();
        let status = KvPutReq {
            namespace: "loop_status".into(),
            key: root.clone(),
            value: json!(self.status),
        };
        ctx.call_service(services::STORAGE, "kv_put", Payload::json(&status)?)
            .await?;
        for sid in sessions {
            let draft = tracker
                .drafts
                .get(&sid)
                .filter(|text| !text.is_empty())
                .map(|text| json!(text));
            let exec = tracker
                .exec_drafts
                .get(&sid)
                .filter(|(text, _)| !text.is_empty())
                .map(|(text, backend)| json!({"text":text,"backend":backend}));
            write(ctx, STREAM_NS, &sid, draft).await?;
            write(ctx, EXEC_STREAM_NS, &sid, exec).await?;
        }
        let status = Payload::json(&json!({"kind":"status","session_id":root}))?;
        let _ = ctx.emit(topics::UI_UPDATED, status).await;
        Ok(())
    }
}

async fn write(
    ctx: &Context,
    namespace: &str,
    key: &str,
    value: Option<Value>,
) -> Result<(), KernelError> {
    let namespace = namespace.to_owned();
    let key = key.to_owned();
    let (method, req) = match value {
        Some(value) => (
            "kv_put",
            Payload::json(&KvMutation::ephemeral(KvPutReq {
                namespace,
                key,
                value,
            }))?,
        ),
        None => ("kv_delete", Payload::json(&KvDeleteReq { namespace, key })?),
    };
    ctx.call_service(services::STORAGE, method, req).await?;
    Ok(())
}
