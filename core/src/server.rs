//! Authenticated server/node RPC carried over a dedicated QUIC stream type.
//!
//! Discovery TXT records are unauthenticated hints. Role, capabilities, and
//! effective grants returned here are bound to the peer's verified TLS
//! identity and must be what clients use for final UI decisions.

use crate::device::{DeviceCapabilities, DeviceRole};
use crate::error::{ConnectedError, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const SERVER_RPC_VERSION: u32 = 1;
pub const MAX_SERVER_RPC_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareMode {
    ReadOnly,
    UploadOnly,
    ReadWrite,
}

impl ShareMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ShareMode::ReadOnly => "read_only",
            ShareMode::UploadOnly => "upload_only",
            ShareMode::ReadWrite => "read_write",
        }
    }
}

impl std::str::FromStr for ShareMode {
    type Err = ();

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" | "ro" => Ok(ShareMode::ReadOnly),
            "upload_only" | "upload" => Ok(ShareMode::UploadOnly),
            "read_write" | "readwrite" | "rw" => Ok(ShareMode::ReadWrite),
            _ => Err(()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub protocol_version: u32,
    pub device_id: String,
    pub device_name: String,
    pub app_version: String,
    pub role: DeviceRole,
    pub capabilities: DeviceCapabilities,
    /// Capabilities this specific peer may use. For non-server nodes this
    /// mirrors the advertised local capabilities; for servers it includes
    /// the peer's effective grants.
    pub granted: DeviceCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareSummary {
    pub id: String,
    pub name: String,
    pub mode: ShareMode,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    pub server_name: String,
    pub version: String,
    pub uptime_secs: u64,
    pub inbox_files: u64,
    pub inbox_bytes: u64,
    pub storage_total_bytes: Option<u64>,
    pub storage_available_bytes: Option<u64>,
    pub active_transfers: u64,
    pub trusted_devices: u64,
    pub shares: Vec<ShareSummary>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerRequest {
    NodeInfo,
    Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerResponse {
    NodeInfo { info: NodeInfo },
    Status { status: ServerStatus },
    Error { message: String },
}

impl ServerResponse {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
        }
    }

    pub fn into_result(self) -> Result<ServerResponse> {
        match self {
            ServerResponse::Error { message } => Err(ConnectedError::Protocol(message)),
            other => Ok(other),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRpcRequest {
    pub version: u32,
    pub request: ServerRequest,
}

impl ServerRpcRequest {
    pub fn new(request: ServerRequest) -> Self {
        Self {
            version: SERVER_RPC_VERSION,
            request,
        }
    }
}

/// Server-side handler. It is called only after the transport has verified
/// the peer's TLS fingerprint is trusted; the handler still enforces its own
/// per-device grants and returns [`ServerResponse::Error`] when denied.
pub trait ServerRpcProvider: Send + Sync {
    fn handle_server_request(
        &self,
        peer_fingerprint: &str,
        request: ServerRequest,
    ) -> ServerResponse;
}

pub async fn write_server_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    request: &ServerRpcRequest,
) -> Result<()> {
    let bytes = serde_json::to_vec(request)?;
    write_frame(writer, &bytes).await
}

pub async fn read_server_request<R: AsyncRead + Unpin>(reader: &mut R) -> Result<ServerRpcRequest> {
    let bytes = read_frame(reader).await?;
    serde_json::from_slice(&bytes).map_err(ConnectedError::from)
}

pub async fn write_server_response<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &ServerResponse,
) -> Result<()> {
    let bytes = serde_json::to_vec(response)?;
    write_frame(writer, &bytes).await
}

pub async fn read_server_response<R: AsyncRead + Unpin>(reader: &mut R) -> Result<ServerResponse> {
    let bytes = read_frame(reader).await?;
    serde_json::from_slice(&bytes).map_err(ConnectedError::from)
}

async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_SERVER_RPC_BYTES {
        return Err(ConnectedError::Protocol(format!(
            "server RPC frame size {} is invalid (max {})",
            bytes.len(),
            MAX_SERVER_RPC_BYTES
        )));
    }
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await?;
    writer.write_all(bytes).await?;
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_SERVER_RPC_BYTES {
        return Err(ConnectedError::Protocol(format!(
            "server RPC frame size {} is invalid (max {})",
            len, MAX_SERVER_RPC_BYTES
        )));
    }
    let mut bytes = vec![0u8; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn server_rpc_frames_roundtrip_and_reject_oversized_lengths() {
        let (mut writer, mut reader) = tokio::io::duplex(1024);
        let request = ServerRpcRequest::new(ServerRequest::NodeInfo);
        let task = tokio::spawn(async move {
            write_server_request(&mut writer, &request).await.unwrap();
        });
        let decoded = read_server_request(&mut reader).await.unwrap();
        task.await.unwrap();
        assert_eq!(decoded.version, SERVER_RPC_VERSION);
        assert_eq!(decoded.request, ServerRequest::NodeInfo);

        let (mut writer, mut reader) = tokio::io::duplex(64);
        writer
            .write_all(&((MAX_SERVER_RPC_BYTES as u32) + 1).to_be_bytes())
            .await
            .unwrap();
        drop(writer);
        let error = read_server_response(&mut reader).await.unwrap_err();
        assert!(error.to_string().contains("invalid"), "{error}");
    }
}
