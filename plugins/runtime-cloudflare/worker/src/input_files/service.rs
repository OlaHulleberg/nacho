use std::sync::Mutex;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use nacho_contracts::exec::ExecResult;
use nacho_contracts::file_store::{
    MAX_INLINE_IMAGE_BYTES, OutputObject, ReadBytesRes, ResolveForSessionReq, ResolveForSessionRes,
};
use nacho_contracts::services;
use nacho_kernel::{BoxFuture, Context, KernelError, Manifest, Payload, PluginInstance};
use serde::Deserialize;
use serde_json::json;
use worker::{Env, SqlStorage};

use super::{destination, failed, materialize_failure, object_key, r2, sandbox_request};
use crate::output_ticket::Tickets;

pub(crate) struct FileStore {
    env: Env,
    owner: String,
    sql: SqlStorage,
    tickets: Tickets,
    ctx: Mutex<Option<Context>>,
}

#[derive(Deserialize)]
struct Read {
    #[serde(flatten)]
    file: ResolveForSessionReq,
    max_bytes: u64,
}

impl FileStore {
    pub(crate) fn new(env: Env, owner: String, sql: SqlStorage, tickets: Tickets) -> Self {
        Self {
            env,
            owner,
            sql,
            tickets,
            ctx: Mutex::new(None),
        }
    }

    async fn resolve(
        &self,
        req: ResolveForSessionReq,
    ) -> Result<ResolveForSessionRes, KernelError> {
        let key = object_key(&self.owner, &req.session_id, &req.id);
        let object = r2::bucket(&self.env)?
            .head(&key)
            .await
            .map_err(|_| failed("Could not access attachment storage"))?
            .ok_or_else(|| failed("Attachment was not staged for this session"))?;
        let file = r2::metadata(&self.sql, &key, &object)?;
        let read = OutputObject {
            key: key.clone(),
            etag: object.etag(),
            size_bytes: file.size_bytes,
        };
        let target = destination(&key, file);
        let (origin, token) = self
            .tickets
            .issue(json!({"read": read, "name": target.name}))?;
        let url = format!("{origin}/file/{token}");
        let result = self.materialize(&req.session_id, &url, &target).await;
        self.tickets.revoke(&token);
        result?;
        Ok(target)
    }

    async fn materialize(
        &self,
        session: &str,
        url: &str,
        target: &ResolveForSessionRes,
    ) -> Result<(), KernelError> {
        let ctx = self
            .ctx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| failed("File store is not mounted"))?;
        let req = Payload::json(&sandbox_request(session, url, target)?)?;
        let result: ExecResult = ctx
            .call_service(services::EXEC, "exec", req)
            .await?
            .parse_json()?;
        if let Some(reason) = materialize_failure(
            result.exit_code,
            &result.stdout,
            &result.stderr,
            target.session_path.as_deref(),
        ) {
            return Err(failed(&format!(
                "Could not download attachment into the Linux sandbox ({reason})"
            )));
        }
        Ok(())
    }

    async fn read(&self, req: Read) -> Result<ReadBytesRes, KernelError> {
        let key = object_key(&self.owner, &req.file.session_id, &req.file.id);
        let object = r2::bucket(&self.env)?
            .get(&key)
            .execute()
            .await
            .map_err(|_| failed("Could not read attachment"))?
            .ok_or_else(|| failed("Attachment was not staged for this session"))?;
        let file = r2::metadata(&self.sql, &key, &object)?;
        if file.size_bytes > req.max_bytes.min(MAX_INLINE_IMAGE_BYTES) {
            return Err(failed("Attachment exceeds inline limit"));
        }
        let bytes = object
            .body()
            .ok_or_else(|| failed("Missing attachment body"))?
            .bytes()
            .await
            .map_err(|_| failed("Incomplete attachment body"))?;
        if bytes.len() as u64 != file.size_bytes {
            return Err(failed("Attachment size mismatch"));
        }
        Ok(ReadBytesRes {
            bytes_base64: STANDARD.encode(bytes),
            size_bytes: file.size_bytes,
        })
    }
}

impl PluginInstance for FileStore {
    fn describe(&self) -> Manifest {
        Manifest {
            id: "nacho.cf.file-store".to_owned(),
            version: "0.1.0".to_owned(),
            provides: vec![services::FILE_STORE.to_owned()],
            requires: Vec::new(),
        }
    }

    fn mount<'a>(&'a self, ctx: Context, _: Payload) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            ctx.provide_service(services::FILE_STORE)?;
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = Some(ctx);
            Ok(())
        })
    }

    fn unmount<'a>(&'a self) -> BoxFuture<'a, Result<(), KernelError>> {
        Box::pin(async move {
            *self.ctx.lock().unwrap_or_else(|e| e.into_inner()) = None;
            Ok(())
        })
    }

    fn invoke_service<'a>(
        &'a self,
        _: &'a str,
        method: &'a str,
        input: Payload,
    ) -> BoxFuture<'a, Result<Payload, KernelError>> {
        Box::pin(async move {
            match method {
                "resolve_for_session" => Payload::json(&self.resolve(input.parse_json()?).await?),
                "read_bytes" => Payload::json(&self.read(input.parse_json()?).await?),
                other => Err(KernelError::plugin("unknown_method", other)),
            }
        })
    }
}
