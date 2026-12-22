use super::*;
use nacho_contracts::file_store::{OUTPUT_CHANGES, OutputChange};

pub(crate) async fn root(host: &impl Host, id: &str) -> Result<String, HostError> {
    let source: Option<(String, String)> = store::get(host, "session_output_origins", id).await?;
    if let Some((runtime, root)) = source
        && runtime == RUNTIME_ID
    {
        return Ok(root);
    }
    root_session_id(host, id).await
}

pub(crate) async fn flush(host: &impl Host, config: &CloudflareConfig) -> Result<(), HostError> {
    let namespace = format!("{OUTPUT_CHANGES}:{RUNTIME_ID}");
    let jobs = collections::list(host, &namespace).await?;
    for (key, value) in jobs.into_iter().take(32) {
        let request: OutputChange = decode(value)?;
        if !crate::decisions::safe_session_id(&request.root)
            || !crate::decisions::safe_session_id(&request.session_id)
        {
            return Err(invalid());
        }
        let method = format!("service/{}/change_attachment_refs", services::TOOLS);
        let url = api::worker_endpoint(config, &request.root, &method);
        let result: Value = api::post_json(host, config, &url, &request).await?;
        if result["ok"] != true {
            return Err(invalid());
        }
        collections::write(host, &namespace, &key, &Value::Null).await?;
    }
    Ok(())
}
