use nacho_contracts::file_store::OutputObject;
use nacho_contracts::session::GetSessionRes;
use nacho_kernel::{KernelError, Payload};
use nacho_orchestration::{Direction, FileTransfer, TransferSource};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{CfExecRouterPlugin, container_cf, handle_exec, outputs, plugin_err, sandbox_service};
use crate::peer_threads::check_account_thread;
use crate::storage_do::read_kv;
use crate::worker_app::{SESSION_BINDING, worker_failure};

const ROUTE: &str = "/internal/orchestration/file";

#[derive(Deserialize)]
struct Request {
    caller: String,
    transfer: FileTransfer,
    object: Option<OutputObject>,
}

fn denied() -> KernelError {
    plugin_err("transfer_denied", "File or thread unavailable for transfer")
}

impl CfExecRouterPlugin {
    async fn authorize_transfer(&self, req: &Request, receiving: bool) -> Result<(), KernelError> {
        let peer = &req.transfer.thread_id;
        let local = if receiving { peer } else { &req.caller };
        if !req.transfer.valid()
            || peer == &req.caller
            || !self.peers.is_self_object(local)?
            || self.workspace_session_id(local).await != *local
        {
            return Err(denied());
        }
        let ctx = self.mounted_ctx().ok_or_else(denied)?;
        let session: GetSessionRes = ctx
            .call_service(
                nacho_contracts::services::SESSION,
                "get_session",
                Payload::json(&json!({"id":local}))?,
            )
            .await?
            .parse_json()?;
        let session = session
            .session
            .filter(|s| s.id == *local && !s.archived && !s.is_subagent())
            .ok_or_else(denied)?;
        if receiving {
            let grant = read_kv::<Value>(&self.sql, "peer_launcher", peer)?.ok_or_else(denied)?;
            if grant["caller"] != req.caller || grant["created"] != session.created_at_ms {
                return Err(denied());
            }
        }
        let row = crate::account::get_thread(&self.env, local).await;
        check_account_thread(local, row.as_ref())
    }

    pub(crate) async fn receive_file(&self, input: Payload) -> Result<Value, KernelError> {
        let req: Request = input.parse_json()?;
        self.authorize_transfer(&req, true).await?;
        let t = &req.transfer;
        match (t.direction, req.object) {
            (Direction::Push, Some(object)) => {
                self.import(&req.caller, &t.thread_id, &t.destination, &object)
                    .await?;
                Ok(json!(object.size_bytes))
            }
            (Direction::Pull, None) => Ok(json!(self.export(&t.thread_id, t).await?)),
            _ => Err(denied()),
        }
    }

    async fn export(&self, id: &str, t: &FileTransfer) -> Result<OutputObject, KernelError> {
        if t.source == TransferSource::Output {
            return self.output_object(id, &t.source_path);
        }
        let input = json!({"session_id":id,"path":t.source_path,
            "container":t.source == TransferSource::Container});
        outputs::snapshot(self, Payload::json(&input)?)
            .await?
            .parse_json::<Option<OutputObject>>()?
            .ok_or_else(|| plugin_err("unavailable", "Object storage required"))
    }

    fn output_object(&self, session: &str, id: &str) -> Result<OutputObject, KernelError> {
        let key = format!("{session}:{id}");
        let meta = read_kv::<Value>(&self.sql, "tool_outputs_v1", &key)?.ok_or_else(denied)?;
        let object = crate::transfer_objects::published(meta, id, js_sys::Date::now() as u64)
            .ok_or_else(denied)?;
        self.check_object(session, &object)?;
        Ok(object)
    }

    fn check_object(&self, source: &str, object: &OutputObject) -> Result<(), KernelError> {
        let ns = self
            .env
            .durable_object(SESSION_BINDING)
            .map_err(worker_failure)?;
        let owner = ns.id_from_name(source).map_err(worker_failure)?;
        crate::transfer_objects::belongs_to(object, &owner.to_string())
            .then_some(())
            .ok_or_else(denied)
    }

    async fn import(
        &self,
        source: &str,
        target: &str,
        path: &str,
        object: &OutputObject,
    ) -> Result<(), KernelError> {
        self.check_object(source, object)?;
        let hydration =
            read_kv::<nacho_contracts::exec::RepoHydration>(&self.sql, "repo_hydration", target)?;
        let init = json!({"session_id":target, "backend":"container","language":"shell",
            "code":":","workspace_deferred":true,"hydration":hydration,"timeout_ms":120000});
        let ready = handle_exec(self, Payload::json(&init)?).await?;
        if ready.exit_code != 0 {
            return Err(plugin_err(
                "sandbox_unavailable",
                "Could not hydrate target sandbox",
            ));
        }
        let mut body = json!({"session_id":target,"path":path,"object":object});
        match sandbox_service(self, target).await?.as_deref() {
            Some("service.sandbox.cloudflare") | None => {
                container_cf::import_file(&self.env, target, body)
                    .await
                    .map_err(|e| plugin_err("import_failed", e))
            }
            Some(service) => {
                let ctx = self.mounted_ctx().ok_or_else(denied)?;
                let (url, token) = self
                    .tickets
                    .issue(json!({"read":object,"name":"transfer.bin"}))?;
                body["url"] = json!(format!("{url}/file/{token}"));
                let result = ctx
                    .call_service(service, "import_file", Payload::json(&body)?)
                    .await;
                self.tickets.revoke(&token);
                if result?.parse_json::<Value>()?["size_bytes"] != object.size_bytes {
                    return Err(denied());
                }
                Ok(())
            }
        }
    }
}

pub(super) async fn run(
    plugin: &CfExecRouterPlugin,
    input: Payload,
) -> Result<Payload, KernelError> {
    let mut req: Request = input.parse_json()?;
    let t = &mut req.transfer;
    if t.source == TransferSource::Attachment && t.direction == Direction::Push {
        let path = &t.source_path;
        t.source_path = path
            .strip_prefix("/home/user/workspace/")
            .or_else(|| path.strip_prefix("/workspace/"))
            .unwrap_or(path)
            .to_owned();
        t.source = TransferSource::Container;
    }
    plugin.authorize_transfer(&req, false).await?;
    let t = &req.transfer;
    let peer = &t.thread_id;
    let row = crate::account::get_thread(&plugin.env, peer).await;
    check_account_thread(peer, row.as_ref())?;
    let mut body = json!({"caller":req.caller,"transfer":t});
    let bucket = plugin.env.bucket("NACHO_STORAGE").map_err(|_| denied())?;
    let (source, object) = match t.direction {
        Direction::Push => (&req.caller, plugin.export(&req.caller, t).await?),
        Direction::Pull => (peer, plugin.peers.post_session(peer, ROUTE, &body).await?),
    };
    plugin.check_object(source, &object)?;
    let result = match t.direction {
        Direction::Push => {
            body["object"] = json!(object);
            plugin.peers.post_session::<u64>(peer, ROUTE, &body).await
        }
        Direction::Pull => plugin
            .import(peer, &req.caller, &t.destination, &object)
            .await
            .map(|()| object.size_bytes),
    };
    if t.source != TransferSource::Output {
        bucket.delete(&object.key).await.map_err(worker_failure)?;
    }
    if result? != object.size_bytes {
        return Err(denied());
    }
    Payload::json(&object.size_bytes)
}
