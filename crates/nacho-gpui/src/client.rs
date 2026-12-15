use nacho_contracts::file_store::AttachmentRef;
use nacho_host_local::client::send_json;
pub use nacho_host_local::client::{ClientError, DEFAULT_LOCAL_RPC_URL, EndpointKind, NachoClient};

pub struct FileUpload<'a> {
    pub scope_id: &'a str,
    pub name: &'a str,
    pub mime_type: &'a str,
    pub bytes: Vec<u8>,
}

pub async fn upload_file(
    client: &NachoClient,
    endpoint: &EndpointKind,
    file: FileUpload<'_>,
) -> Result<AttachmentRef, ClientError> {
    let url = files_upload_url(endpoint)?;
    let encoded_name = percent_encode_header(file.name);
    let content_type =
        if file.mime_type.trim().is_empty() { "application/octet-stream" } else { file.mime_type };
    let request = client
        .request(reqwest::Method::POST, &url)
        .header("X-File-Name", encoded_name)
        .header("X-Scope-Id", file.scope_id)
        .header("Content-Type", content_type)
        .body(file.bytes);
    send_json(request).await
}

pub fn files_upload_url(endpoint: &EndpointKind) -> Result<String, ClientError> {
    let url = endpoint.display_url().trim().trim_end_matches('/');
    let (base, kind) = match endpoint {
        EndpointKind::Local(_) => {
            let base = url.strip_suffix("/rpc").unwrap_or(url);
            (base.strip_suffix("/ws").unwrap_or(base), "local")
        }
        EndpointKind::RemoteHttp { .. } => (url, "remote"),
    };
    if base.is_empty() {
        return Err(ClientError::Network(format!("invalid {kind} endpoint")));
    }
    Ok(format!("{base}/files"))
}

fn percent_encode_header(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_files_upload_url_and_encodes_headers() {
        let local = EndpointKind::default_local();
        let remote = EndpointKind::from_input("https://nacho.example/");
        assert_eq!(files_upload_url(&local).unwrap(), "http://127.0.0.1:7420/files");
        assert_eq!(files_upload_url(&remote).unwrap(), "https://nacho.example/files");
        assert_eq!(percent_encode_header("hello world.md"), "hello%20world.md");
    }
}
