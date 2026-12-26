use std::collections::HashMap;

use nacho_contracts::file_store::AttachmentRef;
use nacho_kernel::KernelError;
use worker::{Bucket, Env, Object, UploadedPart};

use super::{PART_BYTES, decode_part, failed, object_key};
use crate::attachment_upload::{PendingUpload, UploadPart, UploadResult};

fn storage_error(_: worker::Error) -> KernelError {
    failed("Attachment storage operation failed")
}

pub(super) fn bucket(env: &Env) -> Result<Bucket, KernelError> {
    env.bucket("NACHO_STORAGE")
        .map_err(|_| failed("Attachment storage is not configured"))
}

pub(crate) async fn clear_root(env: &Env, owner: &str) -> Result<(), KernelError> {
    let Ok(bucket) = bucket(env) else {
        return Ok(());
    };
    loop {
        let page = bucket
            .list()
            .prefix(super::prefix(owner))
            .execute()
            .await
            .map_err(storage_error)?;
        let keys: Vec<_> = page.objects().iter().map(Object::key).collect();
        if keys.is_empty() {
            return Ok(());
        }
        bucket.delete_multiple(keys).await.map_err(storage_error)?;
        if !page.truncated() {
            return Ok(());
        }
    }
}

pub(super) fn metadata(object: &Object) -> Result<AttachmentRef, KernelError> {
    object
        .custom_metadata()
        .map_err(storage_error)?
        .get("attachment")
        .and_then(|raw| serde_json::from_str::<AttachmentRef>(raw).ok())
        .filter(|file| file.size_bytes == object.size())
        .ok_or_else(|| failed("Missing or inconsistent attachment metadata"))
}

pub(crate) async fn stage(
    env: &Env,
    owner: &str,
    part: UploadPart,
) -> Result<UploadResult, KernelError> {
    let bucket = bucket(env)?;
    let bytes = decode_part(&part)?;
    let UploadPart {
        file,
        session_id,
        pending,
        ..
    } = part;
    let key = object_key(owner, &session_id, &file.id);
    let fields = HashMap::from([(
        "attachment".to_owned(),
        serde_json::to_string(&file).map_err(crate::worker_app::json_failure)?,
    )]);
    if file.size_bytes <= PART_BYTES {
        let object = bucket
            .put(&key, bytes)
            .custom_metadata(fields)
            .execute()
            .await
            .map_err(storage_error)?
            .ok_or_else(|| failed("Attachment upload rejected"))?;
        return complete(object, file);
    }
    let progress = match pending {
        Some(progress) => progress,
        None => {
            let upload = bucket
                .create_multipart_upload(&key)
                .custom_metadata(fields)
                .execute()
                .await
                .map_err(storage_error)?;
            PendingUpload {
                upload_id: upload.upload_id().await,
                etags: Vec::new(),
            }
        }
    };
    multipart(&bucket, key, file, progress, bytes).await
}

async fn multipart(
    bucket: &Bucket,
    key: String,
    file: AttachmentRef,
    mut progress: PendingUpload,
    bytes: Vec<u8>,
) -> Result<UploadResult, KernelError> {
    let upload = bucket
        .resume_multipart_upload(&key, &progress.upload_id)
        .map_err(storage_error)?;
    let number = progress.etags.len() as u16 + 1;
    let result = upload.upload_part(number, bytes).await;
    let part = match result {
        Ok(part) => part,
        Err(err) => {
            let _ = upload.abort().await;
            return Err(storage_error(err));
        }
    };
    progress.etags.push(part.etag());
    if u64::from(number) * PART_BYTES < file.size_bytes {
        return Ok(UploadResult::Continue(progress));
    }
    let parts = progress
        .etags
        .into_iter()
        .enumerate()
        .map(|(i, tag)| UploadedPart::new((i + 1) as u16, tag));
    match upload.complete(parts).await {
        Ok(object) => complete(object, file),
        Err(err) => {
            if let Ok(upload) = bucket.resume_multipart_upload(key, progress.upload_id) {
                let _ = upload.abort().await;
            }
            Err(storage_error(err))
        }
    }
}

fn complete(object: Object, file: AttachmentRef) -> Result<UploadResult, KernelError> {
    if metadata(&object)? != file {
        return Err(failed("Stored attachment does not match upload"));
    }
    Ok(UploadResult::Complete(file))
}
