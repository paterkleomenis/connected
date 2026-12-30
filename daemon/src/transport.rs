//! Unix-domain socket transport for the daemon's local IPC.

use crate::ipc::{
    ErrorCode, EventEnvelope, IPC_PROTOCOL_VERSION, MAX_IPC_LINE_BYTES, Request, Response,
};
use anyhow::{Context, Result, bail};
use fs2::FileExt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("daemon unavailable: {0}")]
    Unavailable(String),
    #[error("{message}")]
    Server { code: ErrorCode, message: String },
    #[error("IPC protocol error: {0}")]
    Protocol(String),
}

pub struct IpcConnection {
    reader: BufReader<OwnedReadHalf>,
    writer: BufWriter<OwnedWriteHalf>,
}

impl IpcConnection {
    pub fn from_stream(stream: UnixStream) -> Result<Self, ClientError> {
        let (read_half, write_half) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(read_half),
            writer: BufWriter::new(write_half),
        })
    }

    pub async fn read_request(&mut self) -> Result<Option<Request>, ClientError> {
        let mut line = Vec::new();
        let read = self
            .reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_IPC_LINE_BYTES {
            return Err(ClientError::Protocol(format!(
                "IPC request exceeds {MAX_IPC_LINE_BYTES} bytes"
            )));
        }
        let line = trim_ascii(&line);
        serde_json::from_slice(line)
            .map(Some)
            .map_err(|error| ClientError::Protocol(format!("invalid IPC request: {error}")))
    }

    pub async fn write_request(&mut self, request: &Request) -> Result<(), ClientError> {
        let bytes = serde_json::to_vec(request)
            .map_err(|error| ClientError::Protocol(format!("failed to encode request: {error}")))?;
        self.write_raw(&bytes).await
    }

    pub async fn read_response(&mut self) -> Result<Option<Response>, ClientError> {
        let mut line = Vec::new();
        let read = self
            .reader
            .read_until(b'\n', &mut line)
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))?;
        if read == 0 {
            return Ok(None);
        }
        if line.len() > MAX_IPC_LINE_BYTES {
            return Err(ClientError::Protocol(format!(
                "IPC response exceeds {MAX_IPC_LINE_BYTES} bytes"
            )));
        }
        let line = trim_ascii(&line);
        serde_json::from_slice(line)
            .map(Some)
            .map_err(|error| ClientError::Protocol(format!("invalid IPC response: {error}")))
    }

    pub async fn write_response(&mut self, response: &Response) -> Result<(), ClientError> {
        let bytes = serde_json::to_vec(response).map_err(|error| {
            ClientError::Protocol(format!("failed to encode response: {error}"))
        })?;
        self.write_raw(&bytes).await
    }

    async fn write_raw(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        if bytes.len() + 1 > MAX_IPC_LINE_BYTES {
            return Err(ClientError::Protocol(format!(
                "IPC message exceeds {MAX_IPC_LINE_BYTES} bytes"
            )));
        }
        self.writer
            .write_all(bytes)
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))?;
        self.writer
            .write_all(b"\n")
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))?;
        self.writer
            .flush()
            .await
            .map_err(|error| ClientError::Unavailable(error.to_string()))
    }
}

fn trim_ascii(mut bytes: &[u8]) -> &[u8] {
    while bytes.first().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(u8::is_ascii_whitespace) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}

/// Verify that the connecting process runs as the same Unix user as the
/// daemon. Called on every accepted IPC connection before reading any data.
pub fn verify_peer_uid(stream: &UnixStream) -> std::io::Result<()> {
    #[allow(unsafe_code)]
    let uid = unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut cred as *mut _ as *mut libc::c_void,
            &mut len,
        );
        if result != 0 {
            return Err(std::io::Error::last_os_error());
        }
        cred.uid
    };
    #[allow(unsafe_code)]
    let expected = unsafe { libc::geteuid() };
    if uid != expected {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!("IPC peer uid {uid} does not match daemon uid {expected}"),
        ));
    }
    Ok(())
}

async fn handshake(connection: &mut IpcConnection) -> Result<(), ClientError> {
    connection
        .write_request(&Request::Hello {
            protocol_version: IPC_PROTOCOL_VERSION,
        })
        .await?;
    match connection.read_response().await? {
        Some(Response::Hello {
            protocol_version, ..
        }) => {
            if protocol_version != IPC_PROTOCOL_VERSION {
                return Err(ClientError::Protocol(format!(
                    "daemon speaks IPC protocol {protocol_version}, CLI expects {IPC_PROTOCOL_VERSION}"
                )));
            }
            Ok(())
        }
        Some(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
        Some(_) => Err(ClientError::Protocol(
            "unexpected response to IPC hello".to_string(),
        )),
        None => Err(ClientError::Unavailable(
            "daemon closed the connection during IPC hello".to_string(),
        )),
    }
}

async fn connect(socket: &Path) -> Result<IpcConnection, ClientError> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|error| ClientError::Unavailable(format!("{} ({error})", socket.display())))?;
    let mut connection = IpcConnection::from_stream(stream)?;
    handshake(&mut connection).await?;
    Ok(connection)
}

/// Perform one request/response exchange with a fresh connection.
pub async fn call(socket: &Path, request: Request) -> Result<Response, ClientError> {
    let mut connection = connect(socket).await?;
    connection.write_request(&request).await?;
    match connection.read_response().await? {
        Some(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
        Some(response) => Ok(response),
        None => Err(ClientError::Unavailable(
            "daemon closed the connection without a response".to_string(),
        )),
    }
}

pub struct EventSubscription {
    connection: IpcConnection,
}

impl EventSubscription {
    /// Wait for the next daemon event. Returns `Ok(None)` when the daemon
    /// closes the stream.
    pub async fn next(&mut self) -> Result<Option<EventEnvelope>, ClientError> {
        match self.connection.read_response().await? {
            Some(Response::Event(envelope)) => Ok(Some(envelope)),
            Some(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
            Some(_) => Err(ClientError::Protocol(
                "unexpected response on event subscription".to_string(),
            )),
            None => Ok(None),
        }
    }
}

pub async fn subscribe_events(socket: &Path) -> Result<EventSubscription, ClientError> {
    let mut connection = connect(socket).await?;
    connection.write_request(&Request::SubscribeEvents).await?;
    match connection.read_response().await? {
        Some(Response::Subscribed) => Ok(EventSubscription { connection }),
        Some(Response::Error { code, message }) => Err(ClientError::Server { code, message }),
        Some(_) => Err(ClientError::Protocol(
            "unexpected response to event subscription".to_string(),
        )),
        None => Err(ClientError::Unavailable(
            "daemon closed the connection before subscribing".to_string(),
        )),
    }
}

/// Exclusive per-user lock held for the lifetime of the daemon process.
pub struct InstanceLock {
    _file: File,
    pub path: PathBuf,
}

pub fn acquire_instance_lock(lock_path: &Path) -> Result<InstanceLock> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(lock_path)
        .with_context(|| format!("failed to open instance lock {}", lock_path.display()))?;
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            bail!("another connectedd instance is already running");
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to lock instance file {}", lock_path.display()));
        }
    }
    let mut file = file;
    let _ = file.set_len(0);
    let _ = writeln!(file, "{}", std::process::id());
    let _ = file.flush();
    Ok(InstanceLock {
        _file: file,
        path: lock_path.to_path_buf(),
    })
}

/// Bind the local IPC listener, cleaning up only a stale socket owned by the
/// current user. Refuses to unlink a live socket or any non-socket path.
pub fn bind_ipc_listener(socket_path: &Path) -> Result<UnixListener> {
    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create socket directory {}", parent.display()))?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to secure socket directory {}", parent.display()))?;
    }

    match std::fs::symlink_metadata(socket_path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() {
                bail!(
                    "refusing to replace non-socket path at {}",
                    socket_path.display()
                );
            }
            #[allow(unsafe_code)]
            let current_uid = unsafe { libc::geteuid() };
            if metadata.uid() != current_uid {
                bail!(
                    "refusing to replace socket {} owned by uid {}",
                    socket_path.display(),
                    metadata.uid()
                );
            }
            match std::os::unix::net::UnixStream::connect(socket_path) {
                Ok(_) => bail!("another connectedd instance is already listening"),
                Err(_) => {
                    std::fs::remove_file(socket_path).with_context(|| {
                        format!("failed to remove stale socket {}", socket_path.display())
                    })?;
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect socket path {}", socket_path.display())
            });
        }
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("failed to bind IPC socket {}", socket_path.display()))?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to secure IPC socket {}", socket_path.display()))?;
    Ok(listener)
}
