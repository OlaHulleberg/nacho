use std::collections::HashMap;

use nacho_contracts::file_store::AttachmentRef;
use nacho_kernel::KernelError;
use worker::{Bucket, Env, Object, SqlStorage, UploadedPart};

use super::{
    METADATA_KEY, METADATA_NAMESPACE, PART_BYTES, decode_metadata, decode_part, encode_metadata,
    failed, head_is_valid, object_key, stored_metadata,
};
use crate::attachment_upload::{PendingUpload, UploadPart, UploadResult};

fn storage_error(_: worker::Error) -> KernelError {
    failed("Attachment storage operation failed")
}

pub(super) fn bucket(env: &Env) -> Result<Bucket, KernelError> {
    env.bucket("NACHO_STORAGE")
        .map_err(|_| failed("Attachment storage is not configured"))
}

pub(crate) async fn clear_root(
    env: &Env,
    owner: &str,
    sql: &SqlStorage,
) -> Result<(), KernelError> {
    clear_objects(env, owner).await?;
    sql.exec(
        super::CLEAR_METADATA,
        vec![METADATA_NAMESPACE.into(), super::prefix(owner).into()],
    )
    .map_err(storage_error)?;
    Ok(())
}

async fn clear_objects(env: &Env, owner: &str) -> Result<(), KernelError> {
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

fn r2_metadata(object: &Object) -> Option<AttachmentRef> {
    decode_metadata(&object.custom_metadata().ok()?)
}

pub(super) fn metadata(
    sql: &SqlStorage,
    key: &str,
    object: &Object,
) -> Result<AttachmentRef, KernelError> {
    stored_metadata(object.size(), r2_metadata(object), || {
        crate::storage_do::read_kv(sql, METADATA_NAMESPACE, key)
    })
}

fn record_metadata(sql: &SqlStorage, key: &str, file: &AttachmentRef) -> Result<(), KernelError> {
    let value = serde_json::to_value(file).map_err(crate::worker_app::json_failure)?;
    crate::storage_do::write_rows(sql, &[(METADATA_NAMESPACE, key, value)])
}

pub(crate) async fn stage(
    env: &Env,
    owner: &str,
    sql: &SqlStorage,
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
    let fields = HashMap::from([(METADATA_KEY.to_owned(), encode_metadata(&file)?)]);
    if file.size_bytes <= PART_BYTES {
        bucket
            .put(&key, bytes)
            .custom_metadata(fields)
            .execute()
            .await
            .map_err(storage_error)?
            .ok_or_else(|| failed("Attachment upload rejected"))?;
        return verify_and_record(&bucket, sql, &key, file).await;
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
    if let Some(next) = multipart(&bucket, &key, file.size_bytes, progress, bytes).await? {
        return Ok(UploadResult::Continue(next));
    }
    verify_and_record(&bucket, sql, &key, file).await
}

async fn multipart(
    bucket: &Bucket,
    key: &str,
    size: u64,
    mut progress: PendingUpload,
    bytes: Vec<u8>,
) -> Result<Option<PendingUpload>, KernelError> {
    let upload = bucket
        .resume_multipart_upload(key, &progress.upload_id)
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
    if u64::from(number) * PART_BYTES < size {
        return Ok(Some(progress));
    }
    let parts = progress
        .etags
        .into_iter()
        .enumerate()
        .map(|(i, tag)| UploadedPart::new((i + 1) as u16, tag));
    match upload.complete(parts).await {
        Ok(_) => Ok(None),
        Err(err) => {
            if let Ok(upload) = bucket.resume_multipart_upload(key, progress.upload_id) {
                let _ = upload.abort().await;
            }
            Err(storage_error(err))
        }
    }
}

async fn verify_and_record(
    bucket: &Bucket,
    sql: &SqlStorage,
    key: &str,
    file: AttachmentRef,
) -> Result<UploadResult, KernelError> {
    let head = bucket.head(key).await.map_err(storage_error)?;
    let result = match head {
        Some(object) if head_is_valid(object.size(), r2_metadata(&object), &file) => {
            record_metadata(sql, key, &file)
        }
        _ => Err(failed("Stored attachment does not match upload")),
    };
    if let Err(err) = result {
        let _ = bucket.delete(key).await;
        return Err(err);
    }
    Ok(UploadResult::Complete(file))
}
