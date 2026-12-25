use std::sync::Arc;

use nacho_kernel::Kernel;
use rpc_acp::RpcAcpPlugin;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

pub const ACP_PROTOCOL_VERSION: u16 =
    agent_client_protocol::schema::ProtocolVersion::LATEST.as_u16();

pub async fn serve_stdio(kernel: Kernel, rpc: Arc<RpcAcpPlugin>) -> Result<(), std::io::Error> {
    serve_stdio_lines(tokio::io::stdin(), tokio::io::stdout(), kernel, rpc).await
}

pub async fn serve_stdio_lines<R, W>(
    reader: R,
    mut writer: W,
    kernel: Kernel,
    rpc: Arc<RpcAcpPlugin>,
) -> Result<(), std::io::Error>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader).lines();
    let (mut wire, mut outbox) = crate::server::wire::Wire::new(kernel, rpc);
    let mut eof = false;
    while !eof || !wire.idle() || !outbox.is_empty() {
        let response = tokio::select! {
            line = lines.next_line(), if !eof => match line? {
                Some(line) if !line.trim().is_empty() => wire.receive(line.as_bytes(), None),
                Some(_) => None,
                None => {
                    wire.input_closed();
                    eof = true;
                    None
                }
            },
            text = outbox.recv() => text,
            update = wire.progress() => update,
        };
        if let Some(text) = response {
            writer.write_all(text.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
    }
    Ok(())
}
