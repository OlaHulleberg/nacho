use nacho_contracts::file_store::OutputObject;
use nacho_contracts::session::{GetSessionRes, SessionMeta};
use nacho_kernel::{KernelError, Payload};
use nacho_orchestration::{Direction, FileTransfer, TransferSource};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{CfExecRouterPlugin, container_cf, outputs, plugin_err, sandbox_service};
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
    async fn session(&self, id: &str) -> Result<Option<SessionMeta>, KernelError> {
        let ctx = self.mounted_ctx().ok_or_else(denied)?;
        let res: GetSessionRes = ctx
            .call_service(
                nacho_contracts::services::SESSION,
                "get_session",
                Payload::json(&json!({"id":id}))?,
            )
            .await?
            .parse_json()?;
        Ok(res.session)
    }

    async fn local_subagent_root(&self, req: &Request) -> Result<Option<String>, KernelError> {
        let peer = &req.transfer.thread_id;
        if !req.transfer.valid() || peer == &req.caller {
            return Err(denied());
        }
        let Some(target) = self.session(peer).await? else {
            return Ok(None);
        };
        let workspace = self.workspace_session_id(peer).await;
        if !crate::transfer_objects::isolated_child(&target, &req.caller, peer, &workspace) {
            return Err(denied());
        }
        let root = crate::worker_app::turns::session_root(&self.sql, &req.caller);
        if !self.peers.is_self_object(&root)? {
            return Err(denied());
        }
        let row = crate::account::get_thread(&self.env, &root).await;
        check_account_thread(&root, row.as_ref())?;
        Ok(Some(root))
    }

    async fn transfer_local(&self, req: &Request, root: &str) -> Result<Payload, KernelError> {
        let t = &req.transfer;
        let caller = self.workspace_session_id(&req.caller).await;
        let (source, target) = crate::transfer_objects::local_endpoints(
            t.direction,
            t.source,
            (&req.caller, &caller),
            &t.thread_id,
        );
        let bucket = self.env.bucket("NACHO_STORAGE").map_err(|_| denied())?;
        let object = self.export(source, t, root).await?;
        let result = self.import(root, target, &t.destination, &object).await;
        if t.source != TransferSource::Output {
            bucket.delete(&object.key).await.map_err(worker_failure)?;
        }
        result?;
        Payload::json(&object.size_bytes)
    }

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
        let session = self
            .session(local)
            .await?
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
            (Direction::Pull, None) => Ok(json!(self.export(&t.thread_id, t, &t.thread_id).await?)),
            _ => Err(denied()),
        }
    }

    async fn export(
        &self,
        id: &str,
        t: &FileTransfer,
        object_owner: &str,
    ) -> Result<OutputObject, KernelError> {
        if t.source == TransferSource::Output {
            return self.output_object(id, &t.source_path, object_owner);
        }
        let input = json!({"session_id":id,"path":t.source_path,
            "container":t.source == TransferSource::Container});
        outputs::snapshot(self, Payload::json(&input)?)
            .await?
            .parse_json::<Option<OutputObject>>()?
            .ok_or_else(|| plugin_err("unavailable", "Object storage required"))
    }

    fn output_object(
        &self,
        session: &str,
        id: &str,
        object_owner: &str,
    ) -> Result<OutputObject, KernelError> {
        let key = format!("{session}:{id}");
        let meta = read_kv::<Value>(&self.sql, "tool_outputs_v1", &key)?.ok_or_else(denied)?;
        let object = crate::transfer_objects::published(meta, id, js_sys::Date::now() as u64)
            .ok_or_else(denied)?;
        self.check_object(object_owner, &object)?;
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

    async fn import_overlay(
        &self,
        id: &str,
        path: &str,
        object: &OutputObject,
    ) -> Result<(), KernelError> {
        let bucket = self.env.bucket("NACHO_STORAGE").map_err(|_| denied())?;
        let item = bucket
            .get(&object.key)
            .execute()
            .await
            .map_err(|_| denied())?
            .ok_or_else(denied)?;
        if item.etag() != object.etag || item.size() != object.size_bytes {
            return Err(denied());
        }
        if item.size() > 8 * 1024 * 1024 {
            return Err(plugin_err(
                "workspace_limit",
                "Transfers over 8 MiB require a running sandbox",
            ));
        }
        let bytes = item
            .body()
            .ok_or_else(denied)?
            .bytes()
            .await
            .map_err(|_| denied())?;
        crate::workspace_broker::import_bytes(&self.broker, id, path, &bytes)
            .map_err(|e| plugin_err("import_failed", e))
    }

    async fn import(
        &self,
        object_owner: &str,
        target: &str,
        path: &str,
        object: &OutputObject,
    ) -> Result<(), KernelError> {
        self.check_object(object_owner, object)?;
        let _guard = self.lock_session(target).await;
        let path = crate::workspace_broker::canonical(path)?;
        if crate::workspace_broker::status(&self.broker, target)
            .map_err(|_| denied())?
            .owner_kind
            == "isolate"
        {
            let ctx = self.mounted_ctx().ok_or_else(denied)?;
            let view =
                crate::workspace_broker::View::open(&self.broker, &self.env, &ctx, target).await?;
            view.check_create(&path).await?;
            return self.import_overlay(target, &path, object).await;
        }
        let mut body = json!({"session_id":target,"path":path,"object":object});
        match sandbox_service(self, target)? {
            "service.sandbox.cloudflare" => container_cf::import_file(&self.env,&self.broker.sql(), target, body)
                .await
                .map_err(|e| plugin_err("import_failed", e)),
            service => {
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
        t.source_path = nacho_contracts::workspace::normalize_workspace_path(path)
            .ok_or_else(denied)?
            .to_owned();
        t.source = TransferSource::Container;
    }
    if let Some(root) = plugin.local_subagent_root(&req).await? {
        return plugin.transfer_local(&req, &root).await;
    }
    plugin.authorize_transfer(&req, false).await?;
    let t = &req.transfer;
    let peer = &t.thread_id;
    let caller=plugin.session(&req.caller).await?.ok_or_else(denied)?;
    let row = crate::account::scoped_thread(&plugin.env, peer,Some(&caller)).await;
    check_account_thread(peer, row.as_ref())?;
    let mut body = json!({"caller":req.caller,"transfer":t});
    let bucket = plugin.env.bucket("NACHO_STORAGE").map_err(|_| denied())?;
    let (source, object) = match t.direction {
        Direction::Push => (
            &req.caller,
            plugin.export(&req.caller, t, &req.caller).await?,
        ),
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
