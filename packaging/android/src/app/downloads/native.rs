use super::{Finished, toast_message, valid_size};
use gpui_mobile::android::jni as bridge;
use jni::{JValue, jni_sig, jni_str};
use nacho_contracts::ui::{UiActionReq, UiClientContext};
use nacho_gpui::{SavedFile, UiTransport};
use nacho_host_local::client::{ClientError, can_open_with_system};
use std::{
    os::fd::{FromRawFd, OwnedFd},
    path::Path,
};
use tokio::{fs::File, io::AsyncWriteExt, task::spawn_blocking};

#[derive(serde::Deserialize)]
struct Begin {
    id: i64,
    fd: i32,
    name: String,
}

struct PendingGuard {
    id: Option<i64>,
    name: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn_blocking(move || finish(id, false, false));
            } else {
                let _ = finish(id, false, false);
            }
        }
    }
}

fn begin(name: String, mime: String) -> Result<(File, PendingGuard), String> {
    let raw = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        let name = env.new_string(name).map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        let mime = env.new_string(mime).map_err(|e| {
            env.exception_clear();
            e.to_string()
        })?;
        env.call_method(
            &activity,
            jni_str!("beginDownload"),
            jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
            &[JValue::Object(&name), JValue::Object(&mime)],
        )
        .and_then(|value| value.l())
        .map(|value| bridge::get_string(env, &value))
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    })?;
    let begin: Begin = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let guard = PendingGuard {
        id: Some(begin.id),
        name: begin.name,
    };
    if begin.fd < 0 {
        return Err("Invalid download descriptor".into());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(begin.fd) };
    Ok((File::from_std(owned.into()), guard))
}

fn finish(id: i64, ok: bool, open: bool) -> Result<Finished, String> {
    let raw = bridge::with_env(|env| {
        let activity = bridge::activity(env)?;
        env.call_method(
            &activity,
            jni_str!("finishDownload"),
            jni_sig!("(JZZ)Ljava/lang/String;"),
            &[JValue::Long(id), JValue::Bool(ok), JValue::Bool(open)],
        )
        .and_then(|value| value.l())
        .map(|value| bridge::get_string(env, &value))
        .map_err(|e| {
            env.exception_clear();
            e.to_string()
        })
    })?;
    serde_json::from_str(&raw).map_err(|e| e.to_string())
}

async fn create(name: String, mime: String) -> Result<(File, PendingGuard), String> {
    spawn_blocking(move || begin(name, mime))
        .await
        .map_err(|e| e.to_string())?
}

async fn publish(guard: PendingGuard, mut file: File, open: bool) -> Result<SavedFile, String> {
    let flushed = file.flush().await;
    let _ = file.sync_all().await;
    drop(file);
    flushed.map_err(|e| e.to_string())?;
    let should_open = open && can_open_with_system(Path::new(&guard.name));
    let result = spawn_blocking(move || {
        let mut guard = guard;
        let id = guard.id.ok_or("Missing download")?;
        let saved = finish(id, true, should_open)?;
        guard.id = None;
        Ok::<_, String>(saved)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(SavedFile {
        message: toast_message(result, should_open),
    })
}

pub(crate) async fn save_download(
    transport: &UiTransport,
    req: UiActionReq,
    client: UiClientContext,
    open: bool,
) -> Result<SavedFile, String> {
    let (_, file, guard) = transport
        .save_download_with_opener(&req, &client, |metadata| {
            let create = create(metadata.name.clone(), metadata.mime_type.clone());
            async move { create.await.map_err(ClientError::Kernel) }
        })
        .await
        .map_err(|e| e.to_string())?;
    publish(guard, file, open).await
}

pub(crate) async fn save_image_bytes(
    name: String,
    mime: String,
    bytes: Vec<u8>,
) -> Result<SavedFile, String> {
    if !valid_size(bytes.len() as u64) {
        return Err("Invalid image size".into());
    }
    let (file, guard) = create(name, mime).await?;
    let mut file = file;
    file.write_all(&bytes).await.map_err(|e| e.to_string())?;
    publish(guard, file, false).await
}
