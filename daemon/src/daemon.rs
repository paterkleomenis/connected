//! Headless Connected daemon runtime and IPC request handling.

use crate::grants::{
    GrantsStore, OPTIONAL_GRANTS, effective_server_grants, validate_optional_grants,
};
use crate::history::{load_history, save_history, trim_transfers};
use crate::hooks::{HookEvent, HookRunner};
use crate::ipc::{
    DeviceInfo, ErrorCode, EventEnvelope, GrantInfo, IPC_PROTOCOL_VERSION,
    PAIRING_REQUEST_TTL_SECS, PairingApproved, PairingOperation, PairingRequestInfo, PairingStart,
    PairingState, PairingTarget, Request, Response, StatusInfo, TransferDirection, TransferInfo,
    TransferStatus, error,
};
use crate::paths::{RuntimeContext, RuntimeOverrides, resolve_context};
use crate::shares::{ResolvedShare, ServerFilesystemProvider, resolve_shares};
use crate::transport::{IpcConnection, bind_ipc_listener, verify_peer_uid};
use anyhow::{Context, Result, bail};
use connected_core::{
    AppMode, ConnectedClient, ConnectedEvent, Device, DeviceCapabilities, DeviceCapability,
    DeviceRole, DeviceType, NodeInfo, ServerRequest, ServerResponse, ServerRpcProvider,
    ServerStatus,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::UnixStream;
use tokio::sync::{broadcast, watch};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

const EVENT_CHANNEL_CAPACITY: usize = 1024;
const MAX_PENDING_REQUESTS: usize = 64;
const MAX_SEND_PATHS: usize = 1024;

#[derive(Debug, Clone, Default)]
pub struct DaemonArgs {
    pub config: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
}

impl DaemonArgs {
    pub fn overrides(&self) -> RuntimeOverrides {
        RuntimeOverrides {
            config: self.config.clone(),
            socket: self.socket.clone(),
            data_dir: self.data_dir.clone(),
            state_dir: self.state_dir.clone(),
            runtime_dir: self.runtime_dir.clone(),
        }
    }
}

#[derive(Debug)]
struct Failure {
    code: ErrorCode,
    message: String,
}

impl Failure {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

type HandlerResult = std::result::Result<Response, Failure>;

struct Model {
    transfers: Vec<TransferInfo>,
    pairing_requests: HashMap<String, PairingRequestInfo>,
    pairing_ops: HashMap<String, PairingOperation>,
    /// Untrusted upload IDs rejected locally. Core emits a cancellation event
    /// after a local reject; these IDs must not become phantom history rows.
    ignored_transfers: HashMap<String, u64>,
    event_seq: u64,
}

struct Shared {
    client: Arc<ConnectedClient>,
    context: RuntimeContext,
    started_at: u64,
    started_instant: Instant,
    model: Mutex<Model>,
    events_tx: broadcast::Sender<EventEnvelope>,
    hooks: HookRunner,
    shutdown_tx: watch::Sender<bool>,
    history_limit: usize,
    grants: Arc<GrantsStore>,
    shares: Vec<ResolvedShare>,
}

struct DaemonServerRpc {
    shared: Weak<Shared>,
}

impl ServerRpcProvider for DaemonServerRpc {
    fn handle_server_request(
        &self,
        peer_fingerprint: &str,
        request: ServerRequest,
    ) -> ServerResponse {
        let Some(shared) = self.shared.upgrade() else {
            return ServerResponse::error("daemon is shutting down");
        };
        match request {
            ServerRequest::NodeInfo => ServerResponse::NodeInfo {
                info: shared.node_info_for(peer_fingerprint),
            },
            ServerRequest::Status => match shared.server_status_for(peer_fingerprint) {
                Ok(status) => ServerResponse::Status { status },
                Err(message) => ServerResponse::error(message),
            },
        }
    }
}

struct SocketCleanup {
    path: PathBuf,
}

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn port_fallback_warning(configured_port: u16, actual_port: u16) -> Option<String> {
    (configured_port != actual_port).then(|| {
        format!(
            "configured UDP port {configured_port} was unavailable; connectedd bound {actual_port} instead. \
             Another local Connected instance (for example Connected Desktop) may be running. \
             Desktop and daemon are independent nodes; use a distinct daemon `name` and `port` if running both."
        )
    })
}

fn ensure_dir(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                bail!("{} exists but is not a real directory", path.display());
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path)
                .with_context(|| format!("failed to create {}", path.display()))?;
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
        }
    }
    Ok(())
}

/// The IPC socket and lock file live directly in the runtime directory, so it
/// must be private to this user. Never chmod an existing directory the user
/// pointed us at (for example `/tmp`): fail with actionable guidance instead.
fn ensure_private_runtime_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let created = match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.file_type().is_dir() {
                bail!("{} exists but is not a real directory", path.display());
            }
            false
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(path)
                .with_context(|| format!("failed to create {}", path.display()))?;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("failed to restrict permissions on {}", path.display()))?;
            true
        }
        Err(error) => {
            return Err(error).with_context(|| format!("failed to inspect {}", path.display()));
        }
    };

    let metadata = std::fs::symlink_metadata(path)
        .with_context(|| format!("failed to inspect {}", path.display()))?;
    #[allow(unsafe_code)]
    let current_uid = unsafe { libc::geteuid() };
    if metadata.uid() != current_uid {
        bail!(
            "runtime directory {} is owned by uid {}, not the daemon user (uid {})",
            path.display(),
            metadata.uid(),
            current_uid
        );
    }
    let mode = metadata.permissions().mode() & 0o777;
    if !created && mode & 0o077 != 0 {
        bail!(
            "runtime directory {} must be private (mode 0700, found {mode:04o}); run `chmod 700 {}` or choose another runtime directory",
            path.display(),
            path.display()
        );
    }
    Ok(())
}

/// Run the headless daemon until SIGINT/SIGTERM or an IPC shutdown request.
pub async fn run(args: DaemonArgs) -> Result<()> {
    let context = resolve_context(&args.overrides())?;
    let paths = context.paths.clone();

    ensure_dir(&paths.data_dir)?;
    ensure_dir(&paths.state_dir)?;
    ensure_private_runtime_dir(&paths.runtime_dir)?;
    ensure_dir(&paths.core_storage)?;
    ensure_dir(&paths.inbox)?;

    // Acquire the per-user shared node lock first so a Desktop process (or an
    // old daemon holding connected-daemon.lock) blocks startup, then keep a
    // runtime-directory instance lock for custom --runtime-dir deployments.
    let shared_lock_path = connected_core::mode::node_lock_path();
    let _shared_mode_lock =
        connected_core::NodeLock::acquire_at(&shared_lock_path, AppMode::Server)?;
    let _instance_lock = if paths.lock_file == shared_lock_path {
        None
    } else {
        Some(connected_core::NodeLock::acquire_at(
            &paths.lock_file,
            AppMode::Server,
        )?)
    };

    let config = &context.config;
    let name = config.resolved_name();
    let port = config.resolved_port();
    let bind = config.resolved_bind();
    let shares = resolve_shares(&context.paths.config_dir, &config.shares);
    for share in &shares {
        if let Some(warning) = &share.warning {
            warn!("{warning}");
        }
    }
    let mut server_capabilities = DeviceCapabilities::for_role(DeviceRole::Server);
    if shares.iter().any(|share| share.root.is_some()) {
        server_capabilities.insert(DeviceCapability::SharesRead);
    }
    let grants = Arc::new(GrantsStore::load(paths.state_dir.join("grants.json")));

    info!(name = %name, port, bind = %bind, role = "server", "starting connectedd");
    let client = if bind.is_unspecified() {
        ConnectedClient::new_with_bind_all_identity(
            name,
            DeviceType::Linux,
            DeviceRole::Server,
            server_capabilities.clone(),
            port,
            Some(paths.core_storage.clone()),
        )
        .await
        .context("failed to initialize Connected core")?
    } else {
        ConnectedClient::new_with_bind_ip_identity(
            name,
            DeviceType::Linux,
            DeviceRole::Server,
            server_capabilities.clone(),
            port,
            bind,
            bind,
            Some(paths.core_storage.clone()),
        )
        .await
        .context("failed to initialize Connected core")?
    };
    if let Some(message) = port_fallback_warning(port, client.local_device().port) {
        warn!("{message}");
    }
    client
        .set_download_dir(paths.inbox.clone())
        .context("failed to configure inbox directory")?;
    client.set_remote_input_enabled(false);

    let now = now_unix();
    let history = load_history(&paths.history_file, now, config.resolved_history_limit());
    let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let shared = Arc::new(Shared {
        client: client.clone(),
        started_at: now,
        started_instant: Instant::now(),
        model: Mutex::new(Model {
            transfers: history,
            pairing_requests: HashMap::new(),
            pairing_ops: HashMap::new(),
            ignored_transfers: HashMap::new(),
            event_seq: 0,
        }),
        events_tx,
        hooks: HookRunner::new(config.hooks.clone()),
        shutdown_tx,
        history_limit: config.resolved_history_limit(),
        grants,
        shares,
        context,
    });

    client.register_server_rpc_provider(Arc::new(DaemonServerRpc {
        shared: Arc::downgrade(&shared),
    }));
    let filesystem_provider = ServerFilesystemProvider::new(
        paths.inbox.clone(),
        shared.shares.clone(),
        shared.grants.clone(),
    )
    .map_err(|error| anyhow::anyhow!("failed to initialize share provider: {error}"))?;
    client.register_filesystem_provider(Box::new(filesystem_provider));

    let listener = bind_ipc_listener(&paths.socket_path)?;
    // Only remove the socket we successfully bound. A failed bind (for
    // example because another daemon is listening at the same path) must
    // never unlink the live daemon's socket on the error path.
    let socket_cleanup = SocketCleanup {
        path: paths.socket_path.clone(),
    };
    info!(
        socket = %paths.socket_path.display(),
        inbox = %paths.inbox.display(),
        "IPC ready"
    );

    let mut core_rx = client.subscribe();
    let core_shared = shared.clone();
    let core_task = tokio::spawn(async move {
        loop {
            match core_rx.recv().await {
                Ok(event) => core_shared.handle_core_event(event),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    warn!(skipped, "core event subscriber lagged");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    let accept_shared = shared.clone();
    let mut accept_task = tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _addr)) => {
                    let connection_shared = accept_shared.clone();
                    tokio::spawn(async move {
                        if let Err(error) = handle_ipc_connection(stream, connection_shared).await {
                            debug!("IPC connection ended: {error}");
                        }
                    });
                }
                Err(error) => {
                    warn!("IPC accept failed: {error}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
    });

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    tokio::select! {
        _ = sigterm.recv() => info!("received SIGTERM; shutting down"),
        _ = sigint.recv() => info!("received SIGINT; shutting down"),
        _ = async {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                if shutdown_rx.changed().await.is_err() {
                    break;
                }
            }
        } => info!("shutdown requested through CLI"),
        result = &mut accept_task => {
            match result {
                Ok(()) => error!("IPC accept task stopped unexpectedly"),
                Err(error) => error!("IPC accept task failed: {error}"),
            }
        }
    }

    accept_task.abort();
    core_task.abort();
    client.shutdown().await;
    drop(socket_cleanup);
    info!("connectedd stopped");
    Ok(())
}

async fn handle_ipc_connection(stream: UnixStream, shared: Arc<Shared>) -> Result<()> {
    if let Err(error) = verify_peer_uid(&stream) {
        warn!("rejected IPC connection: {error}");
        return Ok(());
    }
    let mut connection =
        IpcConnection::from_stream(stream).map_err(|error| anyhow::anyhow!("{error}"))?;
    let mut hello_done = false;

    loop {
        let request = match connection.read_request().await {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(()),
            Err(error) => {
                debug!("closing IPC connection after read error: {error}");
                return Ok(());
            }
        };

        match request {
            Request::Hello { protocol_version } => {
                if protocol_version != IPC_PROTOCOL_VERSION {
                    let response = error(
                        ErrorCode::Unsupported,
                        format!(
                            "daemon speaks IPC protocol {IPC_PROTOCOL_VERSION}, client sent {protocol_version}"
                        ),
                    );
                    let _ = connection.write_response(&response).await;
                    return Ok(());
                }
                hello_done = true;
                connection
                    .write_response(&Response::Hello {
                        protocol_version: IPC_PROTOCOL_VERSION,
                        daemon_version: env!("CARGO_PKG_VERSION").to_string(),
                    })
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
            }
            Request::SubscribeEvents if hello_done => {
                let mut rx = shared.events_tx.subscribe();
                connection
                    .write_response(&Response::Subscribed)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                loop {
                    match rx.recv().await {
                        Ok(envelope) => {
                            if connection
                                .write_response(&Response::Event(envelope))
                                .await
                                .is_err()
                            {
                                return Ok(());
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            let envelope = EventEnvelope {
                                seq: 0,
                                event: "events.lagged".to_string(),
                                data: json!({ "skipped": skipped }),
                            };
                            if connection
                                .write_response(&Response::Event(envelope))
                                .await
                                .is_err()
                            {
                                return Ok(());
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
            Request::Shutdown if hello_done => {
                connection
                    .write_response(&Response::Ok)
                    .await
                    .map_err(|error| anyhow::anyhow!("{error}"))?;
                let _ = shared.shutdown_tx.send(true);
                return Ok(());
            }
            request if hello_done => {
                let response = shared.handle_request(request).await;
                if connection.write_response(&response).await.is_err() {
                    return Ok(());
                }
            }
            _ => {
                let response = error(ErrorCode::BadRequest, "IPC hello required first");
                let _ = connection.write_response(&response).await;
                return Ok(());
            }
        }
    }
}

impl Shared {
    fn emit(&self, event: &str, data: Value) {
        let envelope = {
            let mut model = self.model.lock();
            self.envelope_locked(&mut model, event, data)
        };
        let _ = self.events_tx.send(envelope);
    }

    fn envelope_locked(&self, model: &mut Model, event: &str, data: Value) -> EventEnvelope {
        model.event_seq = model.event_seq.wrapping_add(1);
        EventEnvelope {
            seq: model.event_seq,
            event: event.to_string(),
            data,
        }
    }

    fn save_locked(&self, model: &mut Model) {
        trim_transfers(&mut model.transfers, self.history_limit);
        if let Err(error) = save_history(&self.context.paths.history_file, &model.transfers) {
            warn!("failed to persist transfer history: {error:#}");
        }
    }

    async fn handle_request(self: &Arc<Self>, request: Request) -> Response {
        let result = match request {
            Request::Status => Ok(Response::Status(self.status())),
            Request::ListDevices => Ok(Response::Devices(self.device_views())),
            Request::StartPairing { target } => self.start_pairing(target),
            Request::GetPairingOperation { operation_id } => Ok(Response::PairingOperation(
                self.model.lock().pairing_ops.get(&operation_id).cloned(),
            )),
            Request::ListPairingRequests => self.list_pairing_requests(),
            Request::ApprovePairing { fingerprint } => self.approve_pairing(fingerprint).await,
            Request::RejectPairing { fingerprint } => self.reject_pairing(fingerprint).await,
            Request::Unpair { selector } => self.unpair(selector).await,
            Request::ListGrants => Ok(Response::Grants(self.list_grants())),
            Request::SetGrants {
                selector,
                capabilities,
            } => self.set_grants(selector, capabilities),
            Request::RemoteNodeInfo { selector } => self.remote_node_info(selector).await,
            Request::RemoteStatus { selector } => self.remote_status(selector).await,
            Request::StartSend {
                selector,
                address,
                paths,
            } => self.start_send(selector, address, paths).await,
            Request::ListTransfers {
                active_only,
                limit,
                ids,
            } => Ok(Response::Transfers(self.list_transfers(
                active_only,
                limit,
                ids,
            ))),
            Request::CancelTransfer { transfer_id } => self.cancel_transfer(transfer_id).await,
            _ => Err(Failure::new(
                ErrorCode::BadRequest,
                "unsupported request in this context",
            )),
        };
        result.unwrap_or_else(|failure| error(failure.code, failure.message))
    }

    fn status(&self) -> StatusInfo {
        let devices = self.device_views();
        let now = now_unix();
        let model = self.model.lock();
        let pending = model
            .pairing_requests
            .values()
            .filter(|request| request.expires_at > now)
            .count();
        let active = model
            .transfers
            .iter()
            .filter(|transfer| transfer.status == TransferStatus::Active)
            .count();
        let local = self.client.local_device();
        let address = local
            .ip_addr()
            .map(|ip| SocketAddr::new(ip, local.port).to_string())
            .or_else(|| Some(format!("{}:{}", local.ip, local.port)));

        StatusInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            protocol_version: IPC_PROTOCOL_VERSION,
            local_name: local.name,
            role: local.role.as_str().to_string(),
            capabilities: local
                .capabilities
                .iter()
                .map(|capability| capability.as_str().to_string())
                .collect(),
            device_id: local.id,
            fingerprint: self.client.get_fingerprint(),
            port: local.port,
            address,
            inbox: self.context.paths.inbox.display().to_string(),
            uptime_secs: self.started_instant.elapsed().as_secs(),
            started_at: self.started_at,
            online_devices: devices.iter().filter(|device| device.online).count(),
            trusted_devices: devices.iter().filter(|device| device.trusted).count(),
            active_transfers: active,
            pending_pairing_requests: pending,
        }
    }

    fn device_views(&self) -> Vec<DeviceInfo> {
        let discovered = self.client.get_discovered_devices();
        let trusted = self.client.get_trusted_peers();

        let mut trusted_by_id: HashMap<String, Vec<_>> = HashMap::new();
        for peer in &trusted {
            if let Some(id) = &peer.device_id {
                trusted_by_id
                    .entry(id.clone())
                    .or_default()
                    .push(peer.clone());
            }
        }

        let mut views = Vec::new();
        let mut seen_ids = HashSet::new();
        for device in discovered {
            let matches = trusted_by_id.get(&device.id);
            let peer = matches.and_then(|matches| {
                if matches.len() == 1 {
                    matches.first()
                } else {
                    None
                }
            });
            let ip = device.ip_addr();
            views.push(DeviceInfo {
                id: device.id.clone(),
                name: device.name.clone(),
                device_type: device.device_type.as_str().to_string(),
                role: device.role.as_str().to_string(),
                capabilities: device
                    .capabilities
                    .iter()
                    .map(|capability| capability.as_str().to_string())
                    .collect(),
                online: true,
                trusted: peer.is_some(),
                ip: ip.map(|ip| ip.to_string()),
                port: Some(device.port),
                address: ip.map(|ip| SocketAddr::new(ip, device.port).to_string()),
                fingerprint: peer.map(|peer| peer.fingerprint.clone()),
                last_seen: peer.map(|peer| peer.last_seen),
            });
            seen_ids.insert(device.id);
        }

        for peer in trusted {
            let Some(id) = peer.device_id.clone() else {
                continue;
            };
            if seen_ids.contains(&id) {
                continue;
            }
            views.push(DeviceInfo {
                id: id.clone(),
                name: peer.name.clone().unwrap_or_else(|| id.clone()),
                device_type: "Unknown".to_string(),
                role: "unknown".to_string(),
                capabilities: Vec::new(),
                online: false,
                trusted: true,
                ip: None,
                port: None,
                address: None,
                fingerprint: Some(peer.fingerprint),
                last_seen: Some(peer.last_seen),
            });
        }

        views.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| b.trusted.cmp(&a.trusted))
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        views
    }

    fn resolve_selector(&self, selector: &str, trusted_only: bool) -> Result<DeviceInfo, Failure> {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err(Failure::new(
                ErrorCode::BadRequest,
                "device selector must not be empty",
            ));
        }
        let mut views = self.device_views();
        if trusted_only {
            views.retain(|device| device.trusted);
        }

        let exact_ids: Vec<_> = views
            .iter()
            .filter(|device| device.id == selector)
            .cloned()
            .collect();
        if exact_ids.len() == 1 {
            return Ok(exact_ids.into_iter().next().expect("checked length"));
        }
        if exact_ids.len() > 1 {
            return Err(ambiguous_selector(selector, &exact_ids));
        }

        let lower = selector.to_lowercase();
        let exact_names: Vec<_> = views
            .iter()
            .filter(|device| device.name.to_lowercase() == lower)
            .cloned()
            .collect();
        if exact_names.len() == 1 {
            return Ok(exact_names.into_iter().next().expect("checked length"));
        }
        if exact_names.len() > 1 {
            return Err(ambiguous_selector(selector, &exact_names));
        }

        let prefix_matches: Vec<_> = views
            .iter()
            .filter(|device| device.id.to_lowercase().starts_with(&lower))
            .cloned()
            .collect();
        match prefix_matches.len() {
            1 => Ok(prefix_matches.into_iter().next().expect("checked length")),
            0 => Err(Failure::new(
                ErrorCode::NotFound,
                format!(
                    "no {}device matches '{selector}'",
                    if trusted_only { "trusted " } else { "" }
                ),
            )),
            _ => Err(ambiguous_selector(selector, &prefix_matches)),
        }
    }

    fn node_info_for(&self, peer_fingerprint: &str) -> NodeInfo {
        let local = self.client.local_device();
        let granted = effective_server_grants(&self.grants.effective_optional(peer_fingerprint));
        NodeInfo {
            protocol_version: connected_core::server::SERVER_RPC_VERSION,
            device_id: local.id,
            device_name: local.name,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            role: local.role,
            capabilities: local.capabilities,
            granted,
        }
    }

    fn server_status_for(
        &self,
        peer_fingerprint: &str,
    ) -> std::result::Result<ServerStatus, String> {
        if !self
            .grants
            .has_optional(peer_fingerprint, DeviceCapability::StatusRead)
        {
            return Err("Permission denied: status.read grant required".to_string());
        }

        let paths = &self.context.paths;
        let (inbox_files, inbox_bytes) = inbox_stats(&paths.inbox);
        let (storage_total_bytes, storage_available_bytes) = disk_space(&paths.inbox)
            .map(|(total, available)| (Some(total), Some(available)))
            .unwrap_or((None, None));
        let active_transfers = self
            .model
            .lock()
            .transfers
            .iter()
            .filter(|transfer| transfer.status == TransferStatus::Active)
            .count() as u64;
        let trusted_devices = self.client.get_trusted_peers().len() as u64;
        let local = self.client.local_device();

        let mut warnings = Vec::new();
        let mut shares = Vec::new();
        if self
            .grants
            .has_optional(peer_fingerprint, DeviceCapability::SharesRead)
        {
            for share in &self.shares {
                if let Some(warning) = &share.warning {
                    warnings.push(warning.clone());
                }
                shares.push(share.summary());
            }
        }
        if let (Some(total), Some(available)) = (storage_total_bytes, storage_available_bytes)
            && total > 0
            && available.saturating_mul(100) / total < 5
        {
            warnings.push(format!(
                "low disk space: {} available of {}",
                available, total
            ));
        }

        Ok(ServerStatus {
            server_name: local.name,
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime_secs: self.started_instant.elapsed().as_secs(),
            inbox_files,
            inbox_bytes,
            storage_total_bytes,
            storage_available_bytes,
            active_transfers,
            trusted_devices,
            shares,
            warnings,
        })
    }

    fn grant_info_for_peer(&self, peer: &connected_core::PeerInfo) -> GrantInfo {
        let optional = self.grants.effective_optional(&peer.fingerprint);
        GrantInfo {
            device_id: peer
                .device_id
                .clone()
                .unwrap_or_else(|| peer.fingerprint.clone()),
            name: peer
                .name
                .clone()
                .unwrap_or_else(|| "Unknown device".to_string()),
            fingerprint: peer.fingerprint.clone(),
            grants: optional
                .iter()
                .map(|capability| capability.as_str().to_string())
                .collect(),
            file_transfer: true,
        }
    }

    fn list_grants(&self) -> Vec<GrantInfo> {
        let mut grants: Vec<_> = self
            .client
            .get_trusted_peers()
            .iter()
            .map(|peer| self.grant_info_for_peer(peer))
            .collect();
        grants.sort_by_key(|grant| grant.name.to_lowercase());
        grants
    }

    fn set_grants(&self, selector: String, capabilities: Vec<String>) -> HandlerResult {
        let device = self.resolve_selector(&selector, true)?;
        let fingerprint = device.fingerprint.clone().ok_or_else(|| {
            Failure::new(
                ErrorCode::NotTrusted,
                format!("device '{}' is not trusted", device.name),
            )
        })?;
        let peer = self
            .client
            .get_trusted_peers()
            .into_iter()
            .find(|peer| {
                peer.fingerprint == fingerprint
                    && peer.device_id.as_deref() == Some(device.id.as_str())
            })
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::NotTrusted,
                    format!(
                        "device '{}' has no unambiguous trusted identity",
                        device.name
                    ),
                )
            })?;
        let mut parsed = DeviceCapabilities::new();
        for raw in &capabilities {
            let capability: DeviceCapability = raw.parse().map_err(|_| {
                Failure::new(
                    ErrorCode::BadRequest,
                    format!(
                        "unknown capability '{raw}' (allowed: {})",
                        OPTIONAL_GRANTS
                            .iter()
                            .map(|capability| capability.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                )
            })?;
            parsed.insert(capability);
        }
        validate_optional_grants(&parsed)
            .map_err(|error| Failure::new(ErrorCode::BadRequest, format!("{error:#}")))?;
        self.grants
            .set(&fingerprint, peer.device_id.clone(), parsed)
            .map_err(|error| {
                Failure::new(
                    ErrorCode::Internal,
                    format!("failed to persist grants: {error:#}"),
                )
            })?;
        let info = self.grant_info_for_peer(&peer);
        self.emit("device.grants_updated", json!(info));
        Ok(Response::GrantsUpdated(info))
    }

    fn list_pairing_requests(&self) -> HandlerResult {
        let now = now_unix();
        let mut model = self.model.lock();
        model
            .pairing_requests
            .retain(|_, request| request.expires_at > now);
        let mut requests: Vec<_> = model.pairing_requests.values().cloned().collect();
        requests.sort_by_key(|request| std::cmp::Reverse(request.received_at));
        Ok(Response::PairingRequests(requests))
    }

    fn start_pairing(self: &Arc<Self>, target: PairingTarget) -> HandlerResult {
        let (target_label, target_device_id, ip, port) = match target {
            PairingTarget::Device { selector } => {
                let device = self.resolve_selector(&selector, false)?;
                if device.trusted {
                    return Err(Failure::new(
                        ErrorCode::AlreadyTrusted,
                        format!("device '{}' is already trusted", device.name),
                    ));
                }
                if !device.online {
                    return Err(Failure::new(
                        ErrorCode::Offline,
                        format!("device '{}' is not currently reachable", device.name),
                    ));
                }
                let ip = device
                    .ip
                    .as_deref()
                    .and_then(|ip| ip.parse::<IpAddr>().ok())
                    .ok_or_else(|| {
                        Failure::new(ErrorCode::Offline, "device has no usable IP address")
                    })?;
                let port = device
                    .port
                    .filter(|port| *port != 0)
                    .ok_or_else(|| Failure::new(ErrorCode::Offline, "device has no usable port"))?;
                (
                    format!("{} ({})", device.name, SocketAddr::new(ip, port)),
                    Some(device.id),
                    ip,
                    port,
                )
            }
            PairingTarget::Address { ip, port } => {
                if port == 0 {
                    return Err(Failure::new(
                        ErrorCode::BadRequest,
                        "pairing address port must not be zero",
                    ));
                }
                let discovered = self
                    .client
                    .get_discovered_devices()
                    .into_iter()
                    .find(|device| device.ip_addr() == Some(ip) && device.port == port);
                let label = discovered
                    .as_ref()
                    .map(|device| format!("{} ({})", device.name, SocketAddr::new(ip, port)))
                    .unwrap_or_else(|| SocketAddr::new(ip, port).to_string());
                let id = discovered.map(|device| device.id);
                (label, id, ip, port)
            }
        };

        if let Some(id) = &target_device_id {
            let already_trusted = self
                .client
                .get_trusted_peers()
                .iter()
                .any(|peer| peer.device_id.as_deref() == Some(id.as_str()));
            if already_trusted {
                return Err(Failure::new(
                    ErrorCode::AlreadyTrusted,
                    "target device is already trusted",
                ));
            }
        }

        let operation_id = Uuid::new_v4().to_string();
        let started_at = now_unix();
        let operation = PairingOperation {
            id: operation_id.clone(),
            target: target_label.clone(),
            target_device_id: target_device_id.clone(),
            state: PairingState::Pending,
            error: None,
            started_at,
            completed_at: None,
        };
        {
            let mut model = self.model.lock();
            if model
                .pairing_ops
                .values()
                .any(|existing| existing.state == PairingState::Pending)
            {
                return Err(Failure::new(
                    ErrorCode::BadRequest,
                    "another outbound pairing operation is already pending",
                ));
            }
            let cutoff = started_at.saturating_sub(86_400);
            model.pairing_ops.retain(|_, existing| {
                existing.state == PairingState::Pending || existing.started_at >= cutoff
            });
            model.pairing_ops.insert(operation_id.clone(), operation);
        }

        let response = PairingStart {
            operation_id: operation_id.clone(),
            local_name: self.client.local_device().name,
            local_fingerprint: self.client.get_fingerprint(),
            target: target_label,
        };

        let shared = self.clone();
        tokio::spawn(async move {
            shared
                .run_outbound_pairing(operation_id, ip, port, target_device_id)
                .await;
        });

        Ok(Response::PairingStarted(response))
    }

    async fn run_outbound_pairing(
        self: Arc<Self>,
        operation_id: String,
        ip: IpAddr,
        port: u16,
        target_device_id: Option<String>,
    ) {
        let before: HashSet<String> = self
            .client
            .get_trusted_peers()
            .into_iter()
            .map(|peer| peer.fingerprint)
            .collect();

        let result = self.client.send_handshake(ip, port).await;
        match result {
            Ok(()) => {
                let trusted = self.client.get_trusted_peers();
                let new_peers: Vec<_> = trusted
                    .iter()
                    .filter(|peer| !before.contains(&peer.fingerprint))
                    .cloned()
                    .collect();
                // Prefer the resolved target device. For address-only pairing,
                // only use a newly-trusted record when it is unambiguous (an
                // unrelated inbound approval could have completed concurrently).
                let new_peer = target_device_id
                    .as_ref()
                    .and_then(|target_id| {
                        trusted
                            .iter()
                            .find(|peer| peer.device_id.as_deref() == Some(target_id.as_str()))
                            .cloned()
                    })
                    .or_else(|| {
                        if new_peers.len() == 1 {
                            new_peers.into_iter().next()
                        } else {
                            None
                        }
                    });

                let finished =
                    self.finish_pairing_operation(&operation_id, PairingState::Approved, None);
                if let Some(operation) = finished {
                    let data = match &new_peer {
                        Some(peer) => json!({
                            "operation_id": operation.id,
                            "fingerprint": peer.fingerprint,
                            "device_id": peer.device_id,
                            "name": peer.name,
                            "target": operation.target,
                            "local_initiator": true,
                        }),
                        None => json!({
                            "operation_id": operation.id,
                            "fingerprint": null,
                            "device_id": operation.target_device_id,
                            "name": operation.target,
                            "target": operation.target,
                            "local_initiator": true,
                        }),
                    };
                    self.emit("pairing.approved", data);
                    if let Some(peer) = new_peer {
                        self.announce_trusted_peer(&peer);
                    }
                }
            }
            Err(error) => {
                let message = error.to_string();
                let rejected = message.to_ascii_lowercase().contains("reject");
                let state = if rejected {
                    PairingState::Rejected
                } else {
                    PairingState::Failed
                };
                let finished =
                    self.finish_pairing_operation(&operation_id, state, Some(message.clone()));
                if let Some(operation) = finished {
                    self.emit(
                        if rejected {
                            "pairing.rejected"
                        } else {
                            "pairing.failed"
                        },
                        json!({
                            "operation_id": operation.id,
                            "target": operation.target,
                            "error": message,
                        }),
                    );
                }
            }
        }
    }

    fn finish_pairing_operation(
        &self,
        operation_id: &str,
        state: PairingState,
        error: Option<String>,
    ) -> Option<PairingOperation> {
        let mut model = self.model.lock();
        let operation = model.pairing_ops.get_mut(operation_id)?;
        if operation.state != PairingState::Pending {
            return None;
        }
        operation.state = state;
        operation.error = error;
        operation.completed_at = Some(now_unix());
        Some(operation.clone())
    }

    async fn approve_pairing(self: &Arc<Self>, fingerprint: String) -> HandlerResult {
        let request = {
            let now = now_unix();
            let mut model = self.model.lock();
            model
                .pairing_requests
                .retain(|_, request| request.expires_at > now);
            model.pairing_requests.get(&fingerprint).cloned()
        };
        let Some(request) = request else {
            return Err(Failure::new(
                ErrorCode::PairingExpired,
                "pairing request is no longer active",
            ));
        };

        let result = self
            .client
            .approve_pairing_fingerprint(
                &fingerprint,
                Some(request.device_id.clone()),
                request.device_name.clone(),
            )
            .await;
        {
            let mut model = self.model.lock();
            model.pairing_requests.remove(&fingerprint);
        }

        match result {
            Ok(()) => {
                self.emit(
                    "pairing.approved",
                    json!({
                        "fingerprint": fingerprint,
                        "device_id": request.device_id,
                        "name": request.device_name,
                        "local_initiator": false,
                    }),
                );
                self.emit(
                    "device.trusted",
                    json!({
                        "fingerprint": fingerprint,
                        "device_id": request.device_id,
                        "name": request.device_name,
                    }),
                );
                self.dispatch_device_hook(
                    HookEvent::DeviceTrusted,
                    &fingerprint,
                    Some(&request.device_id),
                    &request.device_name,
                );
                Ok(Response::PairingApproved(PairingApproved {
                    fingerprint,
                    device_id: Some(request.device_id),
                    name: request.device_name,
                }))
            }
            Err(error) => Err(Failure::new(
                ErrorCode::Internal,
                format!("core did not complete pairing approval: {error}"),
            )),
        }
    }

    async fn reject_pairing(&self, fingerprint: String) -> HandlerResult {
        let request = {
            let now = now_unix();
            let mut model = self.model.lock();
            model
                .pairing_requests
                .retain(|_, request| request.expires_at > now);
            model.pairing_requests.remove(&fingerprint)
        };
        let Some(request) = request else {
            return Err(Failure::new(
                ErrorCode::PairingExpired,
                "pairing request is no longer active",
            ));
        };

        if let Err(error) = self.client.reject_pairing_fingerprint(&fingerprint).await {
            warn!(%fingerprint, "failed to send pairing rejection: {error}");
        }
        self.emit(
            "pairing.rejected",
            json!({
                "fingerprint": fingerprint,
                "device_id": request.device_id,
                "name": request.device_name,
                "reason": "rejected locally",
            }),
        );
        Ok(Response::PairingRejected { fingerprint })
    }

    async fn unpair(&self, selector: String) -> HandlerResult {
        let device = self.resolve_selector(&selector, true)?;
        let fingerprint = device.fingerprint.clone().ok_or_else(|| {
            Failure::new(
                ErrorCode::NotTrusted,
                format!("device '{}' has no trusted record", device.name),
            )
        })?;
        self.client
            .unpair_device(&fingerprint)
            .await
            .map_err(|error| {
                Failure::new(
                    ErrorCode::Internal,
                    format!("failed to unpair device: {error}"),
                )
            })?;
        if let Err(error) = self.grants.remove_fingerprint(&fingerprint) {
            warn!("failed to remove grants for {fingerprint}: {error:#}");
        }
        if let Err(error) = self.grants.remove_device(&device.id) {
            warn!("failed to remove grants for {}: {error:#}", device.id);
        }
        self.emit(
            "device.unpaired",
            json!({
                "fingerprint": fingerprint,
                "device_id": device.id,
                "name": device.name,
            }),
        );
        self.dispatch_device_hook(
            HookEvent::DeviceUnpaired,
            &fingerprint,
            Some(&device.id),
            &device.name,
        );
        Ok(Response::Unpaired {
            fingerprint,
            device_id: Some(device.id),
            name: device.name,
        })
    }

    fn resolve_online_trusted(
        &self,
        selector: &str,
    ) -> std::result::Result<(DeviceInfo, IpAddr, u16), Failure> {
        let device = self.resolve_selector(selector, true)?;
        if !device.trusted || device.fingerprint.is_none() {
            return Err(Failure::new(
                ErrorCode::NotTrusted,
                format!("device '{}' is not trusted", device.name),
            ));
        }
        let ip = device
            .ip
            .as_deref()
            .and_then(|ip| ip.parse::<IpAddr>().ok())
            .ok_or_else(|| {
                Failure::new(
                    ErrorCode::Offline,
                    format!("device '{}' is not currently reachable", device.name),
                )
            })?;
        let port = device
            .port
            .filter(|port| *port != 0)
            .ok_or_else(|| Failure::new(ErrorCode::Offline, "device has no usable port"))?;
        Ok((device, ip, port))
    }

    fn map_remote_rpc_error(error: connected_core::ConnectedError) -> Failure {
        match error {
            connected_core::ConnectedError::PeerNotTrusted
            | connected_core::ConnectedError::IdentityMismatch => {
                Failure::new(ErrorCode::NotTrusted, "device is not trusted".to_string())
            }
            connected_core::ConnectedError::Protocol(message)
                if message.to_ascii_lowercase().contains("permission denied") =>
            {
                Failure::new(ErrorCode::NotTrusted, message)
            }
            connected_core::ConnectedError::Protocol(message) => {
                Failure::new(ErrorCode::Internal, message)
            }
            connected_core::ConnectedError::Timeout(_)
            | connected_core::ConnectedError::Connection(_)
            | connected_core::ConnectedError::QuicConnect(_)
            | connected_core::ConnectedError::QuicConnection(_) => {
                Failure::new(ErrorCode::Offline, format!("server RPC failed: {error}"))
            }
            other => Failure::new(ErrorCode::Internal, format!("server RPC failed: {other}")),
        }
    }

    async fn remote_node_info(&self, selector: String) -> HandlerResult {
        let (device, ip, port) = self.resolve_online_trusted(&selector)?;
        let info = self
            .client
            .fetch_node_info_for_device(&device.id, ip, port)
            .await
            .map_err(Self::map_remote_rpc_error)?;
        Ok(Response::RemoteNodeInfo(info))
    }

    async fn remote_status(&self, selector: String) -> HandlerResult {
        let (device, ip, port) = self.resolve_online_trusted(&selector)?;
        let status = self
            .client
            .fetch_server_status_for_device(&device.id, ip, port)
            .await
            .map_err(Self::map_remote_rpc_error)?;
        Ok(Response::RemoteStatus(status))
    }

    async fn start_send(
        self: &Arc<Self>,
        selector: String,
        address: Option<SocketAddr>,
        paths: Vec<PathBuf>,
    ) -> HandlerResult {
        if paths.is_empty() {
            return Err(Failure::new(
                ErrorCode::BadRequest,
                "at least one file or directory is required",
            ));
        }
        if paths.len() > MAX_SEND_PATHS {
            return Err(Failure::new(
                ErrorCode::BadRequest,
                format!("too many paths in one request (maximum {MAX_SEND_PATHS})"),
            ));
        }

        let device = self.resolve_selector(&selector, true)?;
        if !device.trusted || device.fingerprint.is_none() {
            return Err(Failure::new(
                ErrorCode::NotTrusted,
                format!("device '{}' is not trusted", device.name),
            ));
        }
        let trusted_peer_exists = self.client.get_trusted_peers().iter().any(|peer| {
            peer.device_id.as_deref() == Some(device.id.as_str())
                && device.fingerprint.as_deref() == Some(peer.fingerprint.as_str())
        });
        if !trusted_peer_exists {
            return Err(Failure::new(
                ErrorCode::NotTrusted,
                format!(
                    "device '{}' has no unambiguous trusted identity",
                    device.name
                ),
            ));
        }

        let (ip, port) = if let Some(address) = address {
            if address.port() == 0 {
                return Err(Failure::new(
                    ErrorCode::BadRequest,
                    "target port must not be zero",
                ));
            }
            (address.ip(), address.port())
        } else {
            let ip = device
                .ip
                .as_deref()
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                .ok_or_else(|| {
                    Failure::new(
                        ErrorCode::Offline,
                        format!(
                            "device '{}' is not currently reachable; pass --addr <ip:port> if you know its address",
                            device.name
                        ),
                    )
                })?;
            let port = device
                .port
                .filter(|port| *port != 0)
                .ok_or_else(|| Failure::new(ErrorCode::Offline, "device has no usable port"))?;
            (ip, port)
        };

        let mut canonical_paths = Vec::with_capacity(paths.len());
        for path in paths {
            let canonical = std::fs::canonicalize(&path)
                .with_context(|| format!("path does not exist: {}", path.display()))
                .map_err(|error| Failure::new(ErrorCode::BadRequest, format!("{error:#}")))?;
            if !canonical.is_file() && !canonical.is_dir() {
                return Err(Failure::new(
                    ErrorCode::BadRequest,
                    format!("not a regular file or directory: {}", canonical.display()),
                ));
            }
            canonical_paths.push(canonical);
        }

        let mut transfers = Vec::new();
        for path in canonical_paths {
            match self
                .client
                .send_file_to_trusted_device(&device.id, ip, port, path.clone())
                .await
            {
                Ok(transfer_id) => {
                    let info = self.register_outgoing_transfer(&transfer_id, &device, &path);
                    transfers.push(info);
                }
                Err(error) => {
                    let code = if matches!(
                        error,
                        connected_core::ConnectedError::PeerNotTrusted
                            | connected_core::ConnectedError::IdentityMismatch
                    ) {
                        ErrorCode::NotTrusted
                    } else {
                        ErrorCode::Internal
                    };
                    let prefix = if transfers.is_empty() {
                        String::new()
                    } else {
                        format!("{} transfer(s) already started; ", transfers.len())
                    };
                    return Err(Failure::new(
                        code,
                        format!(
                            "{prefix}failed to start transfer for {}: {error}",
                            path.display()
                        ),
                    ));
                }
            }
        }

        Ok(Response::SendStarted { transfers })
    }

    fn register_outgoing_transfer(
        &self,
        transfer_id: &str,
        device: &DeviceInfo,
        source_path: &Path,
    ) -> TransferInfo {
        let filename = source_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("unnamed")
            .to_string();
        let total = if source_path.is_file() {
            std::fs::metadata(source_path)
                .map(|metadata| metadata.len())
                .unwrap_or(0)
        } else {
            0
        };

        let mut model = self.model.lock();
        let now = now_unix();
        let info = if let Some(existing) = model
            .transfers
            .iter_mut()
            .find(|transfer| transfer.id == transfer_id)
        {
            existing.peer = device.name.clone();
            existing.peer_device_id = Some(device.id.clone());
            existing.source_path = Some(source_path.display().to_string());
            existing.clone()
        } else {
            let info = TransferInfo {
                id: transfer_id.to_string(),
                direction: TransferDirection::Outgoing,
                peer: device.name.clone(),
                peer_device_id: Some(device.id.clone()),
                filename,
                source_path: Some(source_path.display().to_string()),
                destination_path: None,
                bytes_total: total,
                bytes_transferred: 0,
                status: TransferStatus::Active,
                error: None,
                started_at: now,
                completed_at: None,
            };
            model.transfers.push(info.clone());
            info
        };
        self.save_locked(&mut model);
        info
    }

    fn list_transfers(
        &self,
        active_only: bool,
        limit: Option<usize>,
        ids: Option<Vec<String>>,
    ) -> Vec<TransferInfo> {
        let id_filter: Option<HashSet<String>> = ids.map(|ids| ids.into_iter().collect());
        let mut transfers: Vec<_> = self
            .model
            .lock()
            .transfers
            .iter()
            .filter(|transfer| !active_only || transfer.status == TransferStatus::Active)
            .filter(|transfer| {
                id_filter
                    .as_ref()
                    .is_none_or(|ids| ids.contains(&transfer.id))
            })
            .cloned()
            .collect();
        transfers.sort_by(|a, b| {
            b.started_at
                .cmp(&a.started_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        if let Some(limit) = limit {
            transfers.truncate(limit);
        }
        transfers
    }

    async fn cancel_transfer(&self, transfer_id: String) -> HandlerResult {
        let active_ids: Vec<String> = self
            .model
            .lock()
            .transfers
            .iter()
            .filter(|transfer| transfer.status == TransferStatus::Active)
            .map(|transfer| transfer.id.clone())
            .collect();
        let resolved = if active_ids.iter().any(|id| id == &transfer_id) {
            Some(transfer_id.clone())
        } else {
            let matches: Vec<_> = active_ids
                .iter()
                .filter(|id| id.starts_with(&transfer_id))
                .cloned()
                .collect();
            match matches.len() {
                0 => None,
                1 => matches.into_iter().next(),
                _ => {
                    return Err(Failure::new(
                        ErrorCode::Ambiguous,
                        format!(
                            "transfer ID prefix '{transfer_id}' matches multiple active transfers"
                        ),
                    ));
                }
            }
        };
        let Some(resolved) = resolved else {
            return Err(Failure::new(
                ErrorCode::TransferNotActive,
                format!("no active transfer matches '{transfer_id}'"),
            ));
        };

        let outgoing = self.client.cancel_file_transfer(&resolved);
        let cancelled = match outgoing {
            Ok(()) => true,
            Err(_) => self.client.cancel_incoming_file_transfer(&resolved).is_ok(),
        };
        if !cancelled {
            return Err(Failure::new(
                ErrorCode::TransferNotActive,
                format!("transfer '{resolved}' is no longer active"),
            ));
        }
        Ok(Response::Cancelled {
            transfer_id: resolved,
        })
    }

    fn announce_trusted_peer(&self, peer: &connected_core::PeerInfo) {
        self.emit(
            "device.trusted",
            json!({
                "fingerprint": peer.fingerprint,
                "device_id": peer.device_id,
                "name": peer.name,
            }),
        );
        self.dispatch_device_hook(
            HookEvent::DeviceTrusted,
            &peer.fingerprint,
            peer.device_id.as_deref(),
            peer.name.as_deref().unwrap_or("Unknown device"),
        );
    }

    fn dispatch_device_hook(
        &self,
        event: HookEvent,
        fingerprint: &str,
        device_id: Option<&str>,
        name: &str,
    ) {
        let mut fields = BTreeMap::new();
        fields.insert("fingerprint".to_string(), fingerprint.to_string());
        fields.insert(
            "device_id".to_string(),
            device_id.unwrap_or_default().to_string(),
        );
        fields.insert("name".to_string(), name.to_string());
        let payload = json!({
            "event": event.as_str(),
            "device": {
                "fingerprint": fingerprint,
                "device_id": device_id,
                "name": name,
            }
        });
        self.hooks.dispatch(event, fields, payload);
    }

    fn dispatch_transfer_hook(&self, event: HookEvent, transfer: &TransferInfo) {
        if event == HookEvent::TransferReceived && transfer.destination_path.is_none() {
            warn!(
                transfer_id = %transfer.id,
                "not running transfer.received hook without a safe destination path"
            );
            return;
        }
        let mut fields = BTreeMap::new();
        fields.insert("transfer_id".to_string(), transfer.id.clone());
        fields.insert("filename".to_string(), transfer.filename.clone());
        fields.insert("peer".to_string(), transfer.peer.clone());
        fields.insert("size".to_string(), transfer.bytes_total.to_string());
        fields.insert(
            "direction".to_string(),
            match transfer.direction {
                TransferDirection::Incoming => "incoming",
                TransferDirection::Outgoing => "outgoing",
            }
            .to_string(),
        );
        if let Some(path) = &transfer.destination_path {
            fields.insert("path".to_string(), path.clone());
        }
        if let Some(error) = &transfer.error {
            fields.insert("error".to_string(), error.clone());
        }
        let payload = json!({
            "event": event.as_str(),
            "transfer": transfer,
        });
        self.hooks.dispatch(event, fields, payload);
    }

    fn handle_core_event(&self, event: ConnectedEvent) {
        match event {
            ConnectedEvent::DeviceFound(device) => {
                if let Some(info) = self.device_info_for(&device) {
                    self.emit("device.found", json!(info));
                }
            }
            ConnectedEvent::DeviceLost(device_id) => {
                self.emit("device.lost", json!({ "device_id": device_id }));
            }
            ConnectedEvent::TransferStarting {
                id,
                filename,
                total_size,
                peer_device,
                direction,
            } => self.handle_transfer_starting(id, filename, total_size, peer_device, direction),
            ConnectedEvent::TransferProgress {
                id,
                bytes_transferred,
                total_size,
            } => {
                let mut model = self.model.lock();
                if model.ignored_transfers.contains_key(&id) {
                    return;
                }
                if let Some(transfer) = model.transfers.iter_mut().find(|t| t.id == id) {
                    transfer.bytes_transferred = bytes_transferred;
                    if total_size > 0 {
                        transfer.bytes_total = total_size;
                    }
                }
            }
            ConnectedEvent::TransferCompleted { id, filename } => {
                self.handle_transfer_completed(id, filename);
            }
            ConnectedEvent::TransferFailed { id, error } => {
                self.handle_transfer_failed(id, error);
            }
            ConnectedEvent::TransferRequest {
                id, from_device, ..
            } => {
                // Trusted peers are auto-accepted by core. An untrusted peer
                // reaching this event is rejected: a headless daemon never
                // accepts unsolicited files.
                if let Err(error) = self.client.reject_file_transfer(&id) {
                    warn!(transfer_id = %id, "failed to reject untrusted transfer from {from_device}: {error}");
                } else {
                    info!(transfer_id = %id, from = %from_device, "rejected file transfer from untrusted peer");
                    let now = now_unix();
                    let mut model = self.model.lock();
                    model
                        .ignored_transfers
                        .retain(|_, rejected_at| now.saturating_sub(*rejected_at) < 300);
                    if model.ignored_transfers.len() >= 1024
                        && let Some(oldest) = model
                            .ignored_transfers
                            .iter()
                            .min_by_key(|(_, rejected_at)| **rejected_at)
                            .map(|(transfer_id, _)| transfer_id.clone())
                    {
                        model.ignored_transfers.remove(&oldest);
                    }
                    model.ignored_transfers.insert(id, now);
                }
            }
            ConnectedEvent::PairingRequest {
                fingerprint,
                device_name,
                device_id,
            } => self.handle_pairing_request(fingerprint, device_name, device_id),
            ConnectedEvent::PairingRejected {
                fingerprint,
                device_name,
                device_id,
                reason,
            } => self.handle_pairing_rejected(fingerprint, device_name, device_id, reason),
            ConnectedEvent::DeviceUnpaired {
                device_id,
                device_name,
            } => self.handle_remote_unpair(device_id, device_name),
            ConnectedEvent::Error(message) => warn!("core reported an error: {message}"),
            ConnectedEvent::PairingModeChanged(_)
            | ConnectedEvent::ClipboardReceived { .. }
            | ConnectedEvent::MediaControl { .. }
            | ConnectedEvent::RemoteCommand { .. }
            | ConnectedEvent::Telephony { .. }
            | ConnectedEvent::RemoteInput { .. }
            | ConnectedEvent::RemoteInputSessionStarted { .. }
            | ConnectedEvent::RemoteInputSessionEnded { .. } => {}
        }
    }

    fn device_info_for(&self, device: &Device) -> Option<DeviceInfo> {
        self.device_views()
            .into_iter()
            .find(|info| info.id == device.id)
            .or_else(|| {
                let ip = device.ip_addr();
                Some(DeviceInfo {
                    id: device.id.clone(),
                    name: device.name.clone(),
                    device_type: device.device_type.as_str().to_string(),
                    role: device.role.as_str().to_string(),
                    capabilities: device
                        .capabilities
                        .iter()
                        .map(|capability| capability.as_str().to_string())
                        .collect(),
                    online: true,
                    trusted: false,
                    ip: ip.map(|ip| ip.to_string()),
                    port: Some(device.port),
                    address: ip.map(|ip| SocketAddr::new(ip, device.port).to_string()),
                    fingerprint: None,
                    last_seen: None,
                })
            })
    }

    fn handle_pairing_request(&self, fingerprint: String, device_name: String, device_id: String) {
        if self.client.is_fingerprint_trusted(&fingerprint) {
            // Core also emits PairingRequest for already-trusted handshakes so
            // UIs can refresh state; it is not a request for approval.
            return;
        }
        let now = now_unix();
        let request = PairingRequestInfo {
            fingerprint: fingerprint.clone(),
            device_id,
            device_name,
            received_at: now,
            expires_at: now + PAIRING_REQUEST_TTL_SECS,
        };
        let envelope = {
            let mut model = self.model.lock();
            model
                .pairing_requests
                .retain(|_, request| request.expires_at > now);
            if !model.pairing_requests.contains_key(&fingerprint)
                && model.pairing_requests.len() >= MAX_PENDING_REQUESTS
            {
                warn!("too many pending pairing requests; ignoring new request");
                return;
            }
            model
                .pairing_requests
                .insert(fingerprint.clone(), request.clone());
            self.envelope_locked(&mut model, "pairing.requested", json!(request))
        };
        let _ = self.events_tx.send(envelope);
        info!(%fingerprint, "pairing request pending approval");
    }

    fn handle_pairing_rejected(
        &self,
        fingerprint: String,
        device_name: String,
        device_id: String,
        reason: String,
    ) {
        let finished = {
            let mut model = self.model.lock();
            let operation_id = model
                .pairing_ops
                .values()
                .find(|operation| {
                    operation.state == PairingState::Pending
                        && (operation.target_device_id.as_deref() == Some(device_id.as_str())
                            || operation.target.starts_with(&format!("{device_name} (")))
                })
                .map(|operation| operation.id.clone());
            operation_id.and_then(|id| {
                let operation = model.pairing_ops.get_mut(&id)?;
                operation.state = PairingState::Rejected;
                operation.error = Some(reason.clone());
                operation.completed_at = Some(now_unix());
                Some(operation.clone())
            })
        };
        if let Some(operation) = finished {
            self.emit(
                "pairing.rejected",
                json!({
                    "operation_id": operation.id,
                    "target": operation.target,
                    "fingerprint": fingerprint,
                    "device_id": device_id,
                    "name": device_name,
                    "reason": reason,
                }),
            );
        }
    }

    fn handle_remote_unpair(&self, device_id: String, device_name: String) {
        {
            let mut model = self.model.lock();
            model
                .pairing_requests
                .retain(|_, request| request.device_id != device_id);
        }
        if let Err(error) = self.grants.remove_device(&device_id) {
            warn!("failed to remove grants for remotely unpaired {device_id}: {error:#}");
        }
        let fingerprint = self
            .client
            .get_trusted_peers()
            .into_iter()
            .find(|peer| peer.device_id.as_deref() == Some(device_id.as_str()))
            .map(|peer| peer.fingerprint);
        self.emit(
            "device.unpaired",
            json!({
                "fingerprint": fingerprint,
                "device_id": device_id,
                "name": device_name,
                "remote": true,
            }),
        );
        self.dispatch_device_hook(
            HookEvent::DeviceUnpaired,
            fingerprint.as_deref().unwrap_or(""),
            Some(&device_id),
            &device_name,
        );
    }

    fn handle_transfer_starting(
        &self,
        id: String,
        filename: String,
        total_size: u64,
        peer_device: String,
        direction: connected_core::TransferDirection,
    ) {
        let direction = match direction {
            connected_core::TransferDirection::Incoming => TransferDirection::Incoming,
            connected_core::TransferDirection::Outgoing => TransferDirection::Outgoing,
        };
        let now = now_unix();
        let envelope = {
            let mut model = self.model.lock();
            if model.ignored_transfers.contains_key(&id) {
                return;
            }
            let mut changed = false;
            if let Some(transfer) = model.transfers.iter_mut().find(|t| t.id == id) {
                if transfer.filename != filename {
                    transfer.filename.clone_from(&filename);
                    changed = true;
                }
                if total_size > 0 && transfer.bytes_total != total_size {
                    transfer.bytes_total = total_size;
                    changed = true;
                }
                if (transfer.peer.is_empty() || transfer.peer == "unknown")
                    && transfer.peer != peer_device
                {
                    transfer.peer.clone_from(&peer_device);
                    changed = true;
                }
            } else {
                model.transfers.push(TransferInfo {
                    id: id.clone(),
                    direction,
                    peer: peer_device,
                    peer_device_id: None,
                    filename,
                    source_path: None,
                    destination_path: None,
                    bytes_total: total_size,
                    bytes_transferred: 0,
                    status: TransferStatus::Active,
                    error: None,
                    started_at: now,
                    completed_at: None,
                });
                changed = true;
            }
            let record = model
                .transfers
                .iter()
                .find(|transfer| transfer.id == id)
                .cloned()
                .expect("inserted above");
            // Outgoing sends already persisted a fully populated record in
            // register_outgoing_transfer; avoid a second atomic rewrite when
            // the core start event adds no new information.
            if changed {
                self.save_locked(&mut model);
            }
            self.envelope_locked(&mut model, "transfer.started", json!(record))
        };
        let _ = self.events_tx.send(envelope);
    }

    fn ensure_transfer_placeholder(&self, model: &mut Model, id: &str, filename: &str, now: u64) {
        if model.transfers.iter().any(|transfer| transfer.id == id) {
            return;
        }
        model.transfers.push(TransferInfo {
            id: id.to_string(),
            direction: TransferDirection::Outgoing,
            peer: "unknown".to_string(),
            peer_device_id: None,
            filename: filename.to_string(),
            source_path: None,
            destination_path: None,
            bytes_total: 0,
            bytes_transferred: 0,
            status: TransferStatus::Active,
            error: None,
            started_at: now,
            completed_at: None,
        });
    }

    fn handle_transfer_completed(&self, id: String, filename: String) {
        let now = now_unix();
        let (record, envelope) = {
            let mut model = self.model.lock();
            if model.ignored_transfers.contains_key(&id) {
                return;
            }
            self.ensure_transfer_placeholder(&mut model, &id, &filename, now);
            let inbox = self.context.paths.inbox.clone();
            let record = model
                .transfers
                .iter_mut()
                .find(|transfer| transfer.id == id)
                .expect("placeholder ensured");
            record.status = TransferStatus::Completed;
            record.filename = filename;
            record.error = None;
            record.completed_at = Some(now);
            record.bytes_transferred = record.bytes_total;
            if record.direction == TransferDirection::Incoming && record.destination_path.is_none()
            {
                record.destination_path = safe_inbox_destination(&inbox, &record.filename)
                    .map(|path| path.display().to_string());
            }
            let record = record.clone();
            self.save_locked(&mut model);
            let envelope = self.envelope_locked(&mut model, "transfer.completed", json!(record));
            (record, envelope)
        };
        let _ = self.events_tx.send(envelope);
        if record.direction == TransferDirection::Incoming {
            self.dispatch_transfer_hook(HookEvent::TransferReceived, &record);
        }
    }

    fn handle_transfer_failed(&self, id: String, error_text: String) {
        let now = now_unix();
        let cancelled = error_text.to_ascii_lowercase().contains("cancel");
        let (record, envelope) = {
            let mut model = self.model.lock();
            if model.ignored_transfers.contains_key(&id) {
                return;
            }
            self.ensure_transfer_placeholder(&mut model, &id, "unknown", now);
            let record = model
                .transfers
                .iter_mut()
                .find(|transfer| transfer.id == id)
                .expect("placeholder ensured");
            record.status = if cancelled {
                TransferStatus::Cancelled
            } else {
                TransferStatus::Failed
            };
            record.error = Some(error_text);
            record.completed_at = Some(now);
            let record = record.clone();
            self.save_locked(&mut model);
            let event_name = if cancelled {
                "transfer.cancelled"
            } else {
                "transfer.failed"
            };
            let envelope = self.envelope_locked(&mut model, event_name, json!(record));
            (record, envelope)
        };
        let _ = self.events_tx.send(envelope);
        if !cancelled {
            self.dispatch_transfer_hook(HookEvent::TransferFailed, &record);
        }
    }
}

fn ambiguous_selector(selector: &str, matches: &[DeviceInfo]) -> Failure {
    let candidates: Vec<String> = matches
        .iter()
        .map(|device| format!("{} [{}]", device.name, short_id(&device.id)))
        .collect();
    Failure::new(
        ErrorCode::Ambiguous,
        format!(
            "device selector '{selector}' is ambiguous: {}",
            candidates.join(", ")
        ),
    )
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn inbox_stats(root: &Path) -> (u64, u64) {
    const MAX_VISITED: u64 = 50_000;
    let mut stack = vec![root.to_path_buf()];
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut visited = 0u64;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_VISITED {
                return (files, bytes);
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file()
                && let Ok(metadata) = entry.metadata()
            {
                files += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    (files, bytes)
}

fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    #[allow(unsafe_code)]
    let mut stats: libc::statvfs = unsafe { std::mem::zeroed() };
    #[allow(unsafe_code)]
    let result = unsafe { libc::statvfs(path.as_ptr(), &mut stats) };
    if result != 0 {
        return None;
    }
    let fragment = if stats.f_frsize > 0 {
        stats.f_frsize as u64
    } else {
        stats.f_bsize as u64
    };
    Some((
        (stats.f_blocks as u64).saturating_mul(fragment),
        (stats.f_bavail as u64).saturating_mul(fragment),
    ))
}

fn safe_inbox_destination(inbox: &Path, filename: &str) -> Option<PathBuf> {
    let candidate = Path::new(filename);
    if candidate.as_os_str().is_empty() || candidate.is_absolute() {
        return None;
    }
    if candidate
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(inbox.join(candidate))
}

/// Print parser-friendly time handling helper used by the CLI.
pub fn format_unix_time(timestamp: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(timestamp as i64)
        .ok()
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| timestamp.to_string())
}

/// Initialize tracing from `RUST_LOG` or the supplied config filter.
pub fn init_tracing(configured_filter: &str) {
    use std::io::IsTerminal;
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| configured_filter.to_string());
    let env_filter = tracing_subscriber::EnvFilter::try_new(&filter)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .try_init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn port_fallback_warning_explains_independent_instances() {
        assert!(port_fallback_warning(47999, 47999).is_none());
        let warning = port_fallback_warning(47999, 48000).expect("fallback warning");
        assert!(warning.contains("47999"));
        assert!(warning.contains("48000"));
        assert!(warning.contains("Connected Desktop"));
        assert!(warning.contains("independent nodes"));
    }

    #[test]
    fn private_runtime_dir_never_chmods_shared_existing_directories() {
        let root = std::env::temp_dir().join(format!(
            "connected-daemon-runtime-dir-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).unwrap();

        let shared = root.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = ensure_private_runtime_dir(&shared)
            .expect_err("group/other-accessible existing directory must be refused");
        assert!(error.to_string().contains("must be private"), "{error}");
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o755,
            "existing directory permissions must not be silently changed"
        );

        let fresh = root.join("fresh");
        ensure_private_runtime_dir(&fresh).expect("new private runtime dir");
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
