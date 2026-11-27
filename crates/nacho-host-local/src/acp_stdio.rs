use std::sync::Arc;

use nacho_contracts::protocol::{RpcError, RpcNotification, RpcRequest, RpcResponse};
use nacho_kernel::Kernel;
use rpc_acp::RpcAcpPlugin;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::broadcast::error::RecvError;

pub const ACP_PROTOCOL_VERSION: u16 =
    agent_client_protocol::schema::ProtocolVersion::LATEST.as_u16();

const PARSE_ERROR: i32 = -32700;

pub async fn serve_stdio(kernel: Kernel, rpc: Arc<RpcAcpPlugin>) -> Result<(), std::io::Error> {
    serve_stdio_lines(tokio::io::stdin(), tokio::io::stdout(), kernel, rpc).await
}

pub async fn serve_stdio_lines<R, W>(
    reader: R,
    writer: W,
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
) -> Result<(), std::io::Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut reader = BufReader::new(reader);
    let mut writer = writer;
    let mut notifications = rpc.subscribe_notifications();
    let mut buffer = String::new();
    loop {
        buffer.clear();
        tokio::select! {
            read = reader.read_line(&mut buffer) => {
                if read? == 0 {
                    break;
                }
                let line = buffer.trim();
                if line.is_empty() {
                    continue;
                }
                let response = handle_line(line, &kernel).await;
                write_json_line(&mut writer, &response).await?;
            }
            event = notifications.recv() => {
                if !write_notification(&mut writer, event).await? {
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn handle_line(line: &str, kernel: &Kernel) -> RpcResponse {
    match serde_json::from_str::<RpcRequest>(line) {
        Ok(request) => crate::server::dispatch_via_kernel(kernel, request).await,
        Err(error) => RpcResponse {
            jsonrpc: "2.0".to_owned(),
            id: None,
            result: None,
            error: Some(RpcError {
                code: PARSE_ERROR,
                message: format!("parse error: {error}"),
            }),
        },
    }
}

async fn write_notification<W>(
    writer: &mut W,
    event: Result<RpcNotification, RecvError>,
) -> Result<bool, std::io::Error>
where
    W: AsyncWrite + Unpin,
{
    match event {
        Ok(notification) => {
            write_json_line(writer, &notification).await?;
            Ok(true)
        }
        Err(RecvError::Lagged(_)) => Ok(true),
        Err(RecvError::Closed) => Ok(false),
    }
}

async fn write_json_line<W, T>(writer: &mut W, value: &T) -> Result<(), std::io::Error>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let mut line = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}
