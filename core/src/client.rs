use crate::device::{Device, DeviceCapabilities, DeviceRole, DeviceType};
use crate::discovery::{DiscoveryEvent, DiscoveryService, DiscoverySource};
use crate::error::{ConnectedError, Result};
use crate::events::{ConnectedEvent, TransferDirection};
use crate::file_transfer::{
    ApprovedBatches, FileTransfer, IncomingTransferConfig, TransferProgress,
    create_dir_all_no_symlinks,
};
use crate::input::{self, RemoteInputError, RemoteInputEvent, RemoteInputMessage};
use crate::security::{KeyStore, PeerStatus};
use crate::transport::{MAX_MESSAGE_SIZE, Message, QuicTransport};
use parking_lot::RwLock;
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc, oneshot};
use tracing::{debug, error, info, warn};

type PendingTransferSender = oneshot::Sender<bool>;
#[derive(Clone)]
struct PendingHandshake {
    started_at: Instant,
    fingerprint: Option<String>,
    device_id: Option<String>,
}

type PendingHandshakeMap = HashMap<SocketAddr, PendingHandshake>;

/// A pairing request received from a peer and awaiting local user approval.
#[derive(Clone)]
struct PendingPairingRequest {
    created_at: Instant,
    /// Unauthenticated metadata: the device id the peer claimed. Used for
    /// display and for locally-initiated cancels only — never for
    /// authorization.
    device_id: String,
    /// Address of the connection the request arrived on. Carrying it lets a
    /// fingerprint-keyed reject/cancel notify and invalidate exactly the
    /// connection behind the request without ever having to resolve a target
    /// by unauthenticated `device_id`.
    addr: SocketAddr,
    /// Listening port the peer claimed in its Handshake (best-effort, for the
    /// courtesy reject note — see `end_pairing_fingerprint`).
    listening_port: u16,
}

/// Pending pairing requests, keyed by the peer's **TLS certificate
/// fingerprint** — the only authenticated identity available at this stage.
///
/// Keying by the claimed `device_id` allowed any LAN peer to displace or
/// spoof another device's pending request: device ids are broadcast via mDNS
/// TXT records, and a map insert silently overwrote the legitimate entry, so
/// the user's approval of the real device's prompt could grant trust to the
/// impostor's certificate instead. Trust is granted only for the exact
/// fingerprint shown in the prompt (`trust_device`), which is therefore what
/// the request must be keyed on.
type PendingPairingRequestMap = HashMap<String, PendingPairingRequest>;
type CancelFlag = Arc<AtomicBool>;

/// Sender-side commands for one remote-input session (one peer).
enum RemoteInputCommand {
    /// Open the stream and handshake before the first event, so the desktop
    /// can show its permission prompt while the user is opening the control
    /// panel rather than on the first touch.
    Start,
    Events(Vec<RemoteInputEvent>),
    Stop,
}

struct RemoteInputSession {
    tx: mpsc::Sender<RemoteInputCommand>,
    handle: tokio::task::JoinHandle<()>,
    active: Arc<AtomicBool>,
}

/// Number of queued input batches per peer. Input is lossy under extreme
/// backpressure: a remote pointer generating more than this while the peer is
/// unreachable should not grow memory without bound.
const REMOTE_INPUT_CHANNEL_CAPACITY: usize = 64;
/// Collect events for this long so a high-frequency touch stream becomes a
/// handful of frames instead of one QUIC write per sample.
const REMOTE_INPUT_BATCH_DELAY: Duration = Duration::from_millis(4);
const REMOTE_INPUT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(6);
/// After a failed handshake (desktop disabled, portal denied, asleep), don't
/// reopen on every touch sample. A retry at this cadence lets the session
/// recover shortly after the user enables it on the desktop.
const REMOTE_INPUT_RETRY_DELAY: Duration = Duration::from_secs(2);

/// Identifies accepted remote-input streams in `ConnectedEvent`s. A global
/// counter (rather than one per connection) prevents an old event from a
/// previous connection reusing an id after a reconnect.
static NEXT_INPUT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

fn next_input_session_id() -> u64 {
    let id = NEXT_INPUT_SESSION_ID.fetch_add(1, Ordering::Relaxed);
    if id == 0 {
        NEXT_INPUT_SESSION_ID.fetch_add(1, Ordering::Relaxed).max(1)
    } else {
        id
    }
}

/// Capacity of the broadcast channel used for `ConnectedEvent`s.
///
/// A slow or stalled receiver (e.g. the UI poller) will miss events once the
/// channel is full — `broadcast` drops the oldest unsent items and returns
/// `RecvError::Lagged`.  512 gives a comfortable buffer for bursty discovery
/// and transfer-progress events while keeping memory usage modest.
const EVENT_CHANNEL_CAPACITY: usize = 512;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const PAIRING_MODE_TIMEOUT: Duration = Duration::from_secs(120);
const PENDING_PAIRING_REQUEST_TTL: Duration = Duration::from_secs(300);
/// How often the peer warmer sweeps discovered peers to (re)establish
/// a live QUIC path. Connections idle out, devices roam and reboot — without
/// a sweep, a peer that appears *after* our last dial would never get an
/// outbound attempt from us, and a firewalled peer could never be reached.
/// One dial per peer per interval is negligible LAN chatter, and dials are
/// skipped entirely while a live connection exists.
const PEER_WARM_INTERVAL_SECS: u64 = 60;
/// Delay after startup before the first warm sweep, so mDNS discovery has
/// time to populate the device list.
const PEER_WARM_STARTUP_DELAY_SECS: u64 = 10;
/// After a direct pairing dial fails (classic signature: the peer's host
/// firewall dropped our inbound packets), wait this long for the peer's own
/// warmer to dial us and register a reverse path, then send the pairing
/// handshake over that connection. Covers the warmer sweep interval (60 s)
/// plus dial slack.
const PAIR_REVERSE_PATH_WAIT: Duration = Duration::from_secs(90);
/// Poll interval while waiting for a reverse path during pairing.
const PAIR_REVERSE_PATH_POLL: Duration = Duration::from_secs(2);

static RUSTLS_PROVIDER_INIT: OnceLock<bool> = OnceLock::new();

/// Validate and harden a caller-supplied download destination.
///
/// Security (defense-in-depth): callers derive `local_path` from remote peer
/// data (e.g. a browser-download filename). Enforce here that the leaf cannot
/// traverse (".." / empty / non-UTF8) and that the destination directory is
/// canonicalized, so pre-existing symlinks inside it cannot redirect the write
/// outside the intended tree. Returns the hardened full path to create.
async fn open_hardened_download_file(local_path: &std::path::Path) -> Result<tokio::fs::File> {
    let file_name = local_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ConnectedError::Protocol("Invalid local file path".to_string()))?;
    if file_name == ".." || file_name.is_empty() {
        return Err(ConnectedError::Protocol(
            "Refusing unsafe local file name".to_string(),
        ));
    }
    let parent = local_path
        .parent()
        .ok_or_else(|| ConnectedError::Protocol("Invalid local file path".to_string()))?;
    create_dir_all_no_symlinks(parent).await?;
    let canon_parent = tokio::fs::canonicalize(parent)
        .await
        .map_err(ConnectedError::Io)?;
    let target = canon_parent.join(file_name);
    // Prefer exclusive creation. O_NOFOLLOW / OPEN_REPARSE_POINT ensures the
    // fallback cannot be raced by replacing a regular file with a symlink.
    let mut create_options = tokio::fs::OpenOptions::new();
    create_options.write(true).create_new(true);
    #[cfg(unix)]
    create_options.custom_flags(libc::O_NOFOLLOW);
    #[cfg(windows)]
    {
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        create_options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }

    match create_options.open(&target).await {
        Ok(f) => Ok(f),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let mut overwrite_options = tokio::fs::OpenOptions::new();
            overwrite_options.write(true).truncate(true);
            #[cfg(unix)]
            overwrite_options.custom_flags(libc::O_NOFOLLOW);
            #[cfg(windows)]
            {
                const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
                overwrite_options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
            }
            overwrite_options
                .open(&target)
                .await
                .map_err(ConnectedError::Io)
        }
        Err(e) => Err(ConnectedError::Io(e)),
    }
}

// ---------------------------------------------------------------------------
// Filesystem client RPC helpers.
//
// These wrap every request/response exchange with a deadline. Without one, a
// peer that accepts the QUIC stream but never answers hangs these public
// (UI-callable) APIs forever while the connection stays alive — the idle
// timeout only fires when NO traffic flows at all. Data chunks get a longer
// budget than control messages because a 4 MB chunk on a slow WiFi-Aware link
// can legitimately take on the order of a minute.
// ---------------------------------------------------------------------------

const FS_CTRL_TIMEOUT: Duration = Duration::from_secs(30);
const FS_CHUNK_TIMEOUT: Duration = Duration::from_secs(120);

/// Upper bound for opening an outgoing QUIC stream. `open_bi` waits for peer
/// stream credit (MAX_STREAMS); a peer that never grants any must not hang
/// the caller.
const OPEN_STREAM_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for writing a large control-stream payload (e.g. an MMS/RCS
/// message). Small messages fit the peer's stream window and never block,
/// but a multi-megabyte payload can stall behind a peer that stops reading.
const CONTROL_SEND_TIMEOUT: Duration = Duration::from_secs(120);

async fn send_fs_message<T: serde::Serialize>(
    send: &mut quinn::SendStream,
    message: &T,
    peer_version: u32,
) -> Result<()> {
    tokio::time::timeout(
        FS_CTRL_TIMEOUT,
        crate::file_transfer::send_message(send, message, peer_version),
    )
    .await
    .map_err(|_| ConnectedError::Timeout("filesystem request timed out".to_string()))?
}

async fn recv_fs_message<T: serde::de::DeserializeOwned>(
    recv: &mut quinn::RecvStream,
) -> Result<T> {
    tokio::time::timeout(FS_CHUNK_TIMEOUT, async {
        crate::file_transfer::recv_message_with_limit(recv, 16 * 1024 * 1024)
            .await
            .map(|(message, _)| message)
    })
    .await
    .map_err(|_| ConnectedError::Timeout("filesystem response timed out".to_string()))?
}

fn init_rustls_provider() {
    RUSTLS_PROVIDER_INIT.get_or_init(|| {
        // Both Ok (freshly installed) and Err (already installed by another call)
        // are success cases — the provider is available either way.
        // We intentionally ignore the result since either outcome is acceptable.
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        true
    });
}

fn record_pending_pairing_request(
    pending: &Arc<RwLock<PendingPairingRequestMap>>,
    device_id: String,
    fingerprint: String,
    addr: SocketAddr,
    listening_port: u16,
) {
    let mut requests = pending.write();
    requests.retain(|_, request| request.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
    // Keyed by fingerprint: a repeated Handshake from the same peer only
    // refreshes its timestamp, and a peer claiming someone else's device_id
    // cannot displace that device's pending request.
    requests.insert(
        fingerprint,
        PendingPairingRequest {
            created_at: Instant::now(),
            device_id,
            addr,
            listening_port,
        },
    );
}

/// True when `fingerprint` has a non-expired pending pairing request.
///
/// The fingerprint is the only authenticated identity at this stage, so
/// approval (`trust_device`) must be bound to the fingerprint the user saw in
/// the prompt — never to the unauthenticated `device_id`.
fn has_pending_pairing_request(
    pending: &Arc<RwLock<PendingPairingRequestMap>>,
    fingerprint: &str,
) -> bool {
    let mut requests = pending.write();
    requests.retain(|_, request| request.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
    requests.contains_key(fingerprint)
}

fn clear_pending_pairing_state(
    pending_handshakes: &Arc<RwLock<PendingHandshakeMap>>,
    pending_pairing_requests: &Arc<RwLock<PendingPairingRequestMap>>,
    device_id: Option<&str>,
    fingerprint: Option<&str>,
    addr: Option<SocketAddr>,
) {
    if let Some(device_id) = device_id {
        // `device_id` is unauthenticated metadata. Only locally-initiated
        // cancels (end_pairing) may clear by it; remote messages must clear
        // by fingerprint so a peer can only cancel its own request.
        pending_pairing_requests
            .write()
            .retain(|_, request| request.device_id != device_id);
    }

    if let Some(fingerprint) = fingerprint {
        // Authenticated removal: the connection's TLS fingerprint.
        pending_pairing_requests.write().remove(fingerprint);
    }

    pending_handshakes.write().retain(|entry_addr, pending| {
        if let Some(addr) = addr
            && addr == *entry_addr
        {
            return false;
        }
        // Incoming handshakes use an ephemeral source port, so an address-only
        // cleanup may need to match by IP. Do this only when no authenticated
        // device/fingerprint identity is available; otherwise multiple peers
        // behind the same NAT must remain independent.
        if device_id.is_none()
            && fingerprint.is_none()
            && let Some(addr) = addr
            && addr.ip() == entry_addr.ip()
        {
            return false;
        }
        if let Some(device_id) = device_id
            && pending.device_id.as_deref() == Some(device_id)
        {
            return false;
        }
        if let Some(fingerprint) = fingerprint
            && pending.fingerprint.as_deref() == Some(fingerprint)
        {
            return false;
        }
        true
    });
}

/// Connection-sourced discovery upsert with an identity-conflict guard.
///
/// Security: a claimed `device_id` that is already known must only update
/// that device's endpoint (and the event the UI renders) when the update came
/// over the connection of the certificate associated with that id — otherwise
/// any LAN impostor claiming the id in a forged Handshake could redirect the
/// address book (warm dials, apparent endpoints, UI cards) for an existing
/// device. This applies to `Unpaired` peers too: unpaired still means we know
/// and can enforce the peer's certificate fingerprint. Only genuinely new ids
/// are allowed to establish a first-contact binding.
fn upsert_connected_device_guarded(
    discovery: &DiscoveryService,
    key_store: &Arc<RwLock<KeyStore>>,
    device: Device,
    conn_fingerprint: &str,
) -> Option<DiscoveryEvent> {
    let known = key_store
        .read()
        .known_fingerprints_for_device_id(&device.id);
    if known.len() > 1 {
        warn!(
            "Ignoring endpoint update for device {}: multiple known certificates claim the id",
            device.id
        );
        return None;
    }
    if let Some(expected) = known.first()
        && expected != conn_fingerprint
    {
        warn!(
            "Ignoring endpoint update for known device {} from a different fingerprint {}",
            device.id, conn_fingerprint
        );
        return None;
    }
    discovery.upsert_device_endpoint(device, DiscoverySource::Connected)
}

/// Maximum number of concurrent filesystem stream handlers.
/// Each handler can buffer up to 8 MB per request, so this caps the worst-case
/// memory consumption from FS streams at roughly MAX_CONCURRENT_FS_STREAMS × 8 MB.
const MAX_CONCURRENT_FS_STREAMS: usize = 16;
const MAX_CONCURRENT_INCOMING_TRANSFERS: usize = 8;

pub struct ConnectedClient {
    local_device: Device,
    local_name: Arc<RwLock<String>>,
    discovery: Arc<DiscoveryService>,
    transport: Arc<QuicTransport>,
    event_tx: broadcast::Sender<ConnectedEvent>,
    key_store: Arc<RwLock<KeyStore>>,
    download_dir: Arc<RwLock<PathBuf>>,
    pairing_mode_handle: Arc<RwLock<Option<tokio::task::JoinHandle<()>>>>,
    pending_transfers: Arc<RwLock<HashMap<String, PendingTransferSender>>>,
    /// Track active outgoing file transfers and their cancel flags.
    /// Keyed by transfer_id, stores the cancel atomic flag.
    active_outgoing_transfers: Arc<RwLock<HashMap<String, CancelFlag>>>,
    /// Track active incoming file transfers and their cancel flags.
    /// Keyed by transfer_id, stores the cancel atomic flag.
    active_incoming_transfers: Arc<RwLock<HashMap<String, CancelFlag>>>,
    /// Track handshakes we've sent so matching acks can be auto-trusted.
    /// Entries include the peer fingerprint and device ID once known so cancel/reject
    /// can clear the actual pending relationship instead of relying on timeouts.
    pending_handshakes: Arc<RwLock<PendingHandshakeMap>>,
    /// Track incoming pairing requests that are still valid for explicit trust.
    pending_pairing_requests: Arc<RwLock<PendingPairingRequestMap>>,
    fs_provider: Arc<RwLock<Option<Box<dyn crate::filesystem::FilesystemProvider>>>>,
    server_rpc_provider: Arc<RwLock<Option<Arc<dyn crate::server::ServerRpcProvider>>>>,
    /// Global semaphore bounding concurrent filesystem stream handlers to prevent
    /// memory exhaustion when many peers issue large read requests simultaneously.
    fs_stream_semaphore: Arc<tokio::sync::Semaphore>,
    /// Active/approved batch transfers on this receiver, mapping batch_id -> batch state.
    pub(crate) approved_batches: ApprovedBatches,
    /// Track device IDs we've already sent unpair notifications to, so we don't spam.
    notified_unpairs: Arc<RwLock<HashSet<String>>>,
    /// Local switch for accepting remote keyboard/pointer input. Defaults to
    /// false: a paired peer still cannot type until the desktop user enables
    /// this setting.
    remote_input_enabled: Arc<AtomicBool>,
    /// Active sender-side remote-input sessions keyed by peer address.
    remote_input_sessions: Arc<parking_lot::Mutex<HashMap<SocketAddr, RemoteInputSession>>>,
    /// Handles of long-lived background tasks (cleanup loops, message/stream
    /// dispatchers). Aborted on `shutdown()` so repeated init/shutdown cycles
    /// (e.g. Android service restarts) don't leak tasks and Arcs.
    background_tasks: Arc<RwLock<Vec<tokio::task::JoinHandle<()>>>>,
}

impl ConnectedClient {
    pub async fn new(
        device_name: String,
        device_type: DeviceType,
        port: u16,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        let local_ip = get_local_ip().ok_or_else(|| {
            ConnectedError::InitializationError("Could not determine local IP".to_string())
        })?;

        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            local_ip,
            storage_path,
            None,
        )
        .await
    }

    pub async fn new_with_ip(
        device_name: String,
        device_type: DeviceType,
        port: u16,
        local_ip: IpAddr,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            local_ip,
            storage_path,
            None,
        )
        .await
    }

    pub async fn new_with_bind_all(
        device_name: String,
        device_type: DeviceType,
        port: u16,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        let local_ip = get_local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let bind_ip = IpAddr::V4(Ipv4Addr::UNSPECIFIED);

        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            bind_ip,
            storage_path,
            None,
        )
        .await
    }

    /// Like [`Self::new_with_bind_all`], but advertises explicit node role and
    /// capabilities (used by the headless server daemon).
    pub async fn new_with_bind_all_identity(
        device_name: String,
        device_type: DeviceType,
        role: DeviceRole,
        capabilities: DeviceCapabilities,
        port: u16,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        let local_ip = get_local_ip().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let bind_ip = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            bind_ip,
            storage_path,
            Some((role, capabilities)),
        )
        .await
    }

    pub async fn new_with_bind_ip(
        device_name: String,
        device_type: DeviceType,
        port: u16,
        local_ip: IpAddr,
        bind_ip: IpAddr,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            bind_ip,
            storage_path,
            None,
        )
        .await
    }

    /// Like [`Self::new_with_bind_ip`], but advertises explicit node role and
    /// capabilities (used by the headless server daemon).
    #[allow(clippy::too_many_arguments)]
    pub async fn new_with_bind_ip_identity(
        device_name: String,
        device_type: DeviceType,
        role: DeviceRole,
        capabilities: DeviceCapabilities,
        port: u16,
        local_ip: IpAddr,
        bind_ip: IpAddr,
        storage_path: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        Self::new_with_ip_and_bind(
            device_name,
            device_type,
            port,
            local_ip,
            bind_ip,
            storage_path,
            Some((role, capabilities)),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn new_with_ip_and_bind(
        device_name: String,
        device_type: DeviceType,
        port: u16,
        local_ip: IpAddr,
        bind_ip: IpAddr,
        storage_path: Option<PathBuf>,
        identity: Option<(DeviceRole, DeviceCapabilities)>,
    ) -> Result<Arc<Self>> {
        init_rustls_provider();

        // Load KeyStore first to get the persisted device_id.
        // Uses the async constructor so file IO + retry sleeps yield to the
        // executor instead of blocking this tokio worker.
        let key_store = Arc::new(RwLock::new(
            KeyStore::new_async(storage_path.clone())
                .await
                .map_err(|e| {
                    error!("KeyStore initialization failed: {}", e);
                    ConnectedError::InitializationError(format!(
                        "Failed to load or create identity key store: {}. \
                     Check that the config directory is accessible.",
                        e
                    ))
                })?,
        ));
        let device_id = key_store.read().device_id().to_string();
        info!("KeyStore loaded (device_id={})", device_id);

        let download_dir = if let Some(p) = storage_path {
            p.join("downloads")
        } else {
            dirs::download_dir().unwrap_or_else(std::env::temp_dir)
        };

        if !tokio::fs::try_exists(&download_dir).await.unwrap_or(false) {
            tokio::fs::create_dir_all(&download_dir)
                .await
                .map_err(|e| {
                    error!(
                        "Failed to create download directory {:?}: {}",
                        download_dir, e
                    );
                    ConnectedError::InitializationError(format!(
                        "Failed to create download directory {}: {}",
                        download_dir.display(),
                        e
                    ))
                })?;
        }

        let download_dir = Arc::new(RwLock::new(download_dir));

        // 1. Initialize Transport (QUIC)
        // If port is 0, OS assigns one. We need to know it for mDNS.
        let bind_addr = SocketAddr::new(bind_ip, port);
        let transport = QuicTransport::new(bind_addr, device_id.clone(), key_store.clone())
            .await
            .map_err(|e| {
                error!(
                    "QUIC transport failed to bind on {}: {}. \
                         A firewall or security policy may be blocking UDP socket creation.",
                    bind_addr, e
                );
                ConnectedError::InitializationError(format!(
                    "Failed to start QUIC transport on {}: {}. \
                         If you see 'Access is denied', try running the application once as \
                         Administrator so that firewall rules can be created, or manually allow \
                         this application through Windows Firewall for UDP traffic.",
                    bind_addr, e
                ))
            })?;
        let actual_port = transport.local_addr()?.port();
        info!("QUIC transport listening on port {}", actual_port);

        // 2. Initialize Device Info
        let local_device = Device::new(device_id, device_name, local_ip, actual_port, device_type);
        let local_device = match identity {
            Some((role, capabilities)) => local_device.with_identity(role, capabilities),
            None => local_device,
        };
        let local_name = Arc::new(RwLock::new(local_device.name.clone()));

        // 3. Initialize Discovery (mDNS)
        let discovery = DiscoveryService::new(local_device.clone()).map_err(|e| {
            error!("mDNS discovery initialization failed: {}", e);
            ConnectedError::InitializationError(format!("Failed to start mDNS discovery: {}", e))
        })?;

        // 4. Create Event Bus
        let (event_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);

        let client = Arc::new(Self {
            local_device,
            local_name,
            discovery: Arc::new(discovery),
            transport: Arc::new(transport),
            event_tx,
            key_store,
            download_dir,
            pairing_mode_handle: Arc::new(RwLock::new(None)),
            pending_transfers: Arc::new(RwLock::new(HashMap::new())),
            active_outgoing_transfers: Arc::new(RwLock::new(HashMap::new())),
            active_incoming_transfers: Arc::new(RwLock::new(HashMap::new())),
            pending_handshakes: Arc::new(RwLock::new(HashMap::new())),
            pending_pairing_requests: Arc::new(RwLock::new(HashMap::new())),
            fs_provider: Arc::new(RwLock::new(None)),
            server_rpc_provider: Arc::new(RwLock::new(None)),
            fs_stream_semaphore: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_FS_STREAMS)),
            approved_batches: Arc::new(RwLock::new(HashMap::new())),
            notified_unpairs: Arc::new(RwLock::new(HashSet::new())),
            remote_input_enabled: Arc::new(AtomicBool::new(false)),
            remote_input_sessions: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            background_tasks: Arc::new(RwLock::new(Vec::new())),
        });

        // 5. Start Background Tasks
        client.start_background_tasks().await.map_err(|e| {
            error!("Failed to start background tasks: {}", e);
            e
        })?;

        // 6. Announce Presence
        if let Err(e) = client.discovery.announce() {
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                warn!(
                    "mDNS announce unavailable on {}; continuing without multicast discovery: {}",
                    std::env::consts::OS,
                    e
                );
            }
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            {
                error!("Failed to announce via mDNS: {}", e);
                return Err(e);
            }
        }

        Ok(client)
    }

    /// Register the handler for authenticated node/server RPC requests. The
    /// daemon registers its scoped status/share provider here; desktop/mobile
    /// nodes leave it unset.
    pub fn register_server_rpc_provider(
        &self,
        provider: Arc<dyn crate::server::ServerRpcProvider>,
    ) {
        *self.server_rpc_provider.write() = Some(provider);
    }

    /// Fetch authenticated role/capability/grant information from a trusted
    /// peer. Unlike mDNS TXT hints, this response is bound to the verified TLS
    /// peer identity.
    pub async fn fetch_node_info(
        &self,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::NodeInfo> {
        let expected = self
            .expected_fingerprint_for_endpoint(target_ip, target_port)
            .filter(|fingerprint| self.key_store.read().is_trusted(fingerprint))
            .ok_or(ConnectedError::PeerNotTrusted)?;
        self.fetch_node_info_pinned(&expected, target_ip, target_port)
            .await
    }

    /// Fetch authenticated node info for a trusted device by ID and endpoint,
    /// without relying on discovery to bind the address to a fingerprint.
    pub async fn fetch_node_info_for_device(
        &self,
        device_id: &str,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::NodeInfo> {
        let expected = self.trusted_fingerprint_for_device(device_id)?;
        self.fetch_node_info_pinned(&expected, target_ip, target_port)
            .await
    }

    async fn fetch_node_info_pinned(
        &self,
        expected_fingerprint: &str,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::NodeInfo> {
        match self
            .fetch_server_rpc(
                expected_fingerprint,
                target_ip,
                target_port,
                crate::server::ServerRequest::NodeInfo,
            )
            .await?
        {
            crate::server::ServerResponse::NodeInfo { info } => Ok(info),
            other => Err(ConnectedError::Protocol(format!(
                "unexpected server RPC response: {other:?}"
            ))),
        }
    }

    /// Fetch the server status screen data from a trusted server peer. The
    /// server enforces the `status.read` grant and returns an error otherwise.
    pub async fn fetch_server_status(
        &self,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::ServerStatus> {
        let expected = self
            .expected_fingerprint_for_endpoint(target_ip, target_port)
            .filter(|fingerprint| self.key_store.read().is_trusted(fingerprint))
            .ok_or(ConnectedError::PeerNotTrusted)?;
        self.fetch_server_status_pinned(&expected, target_ip, target_port)
            .await
    }

    /// Fetch trusted-server status by device ID, pinning the endpoint to that
    /// device's stored TLS fingerprint.
    pub async fn fetch_server_status_for_device(
        &self,
        device_id: &str,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::ServerStatus> {
        let expected = self.trusted_fingerprint_for_device(device_id)?;
        self.fetch_server_status_pinned(&expected, target_ip, target_port)
            .await
    }

    async fn fetch_server_status_pinned(
        &self,
        expected_fingerprint: &str,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<crate::server::ServerStatus> {
        match self
            .fetch_server_rpc(
                expected_fingerprint,
                target_ip,
                target_port,
                crate::server::ServerRequest::Status,
            )
            .await?
        {
            crate::server::ServerResponse::Status { status } => Ok(status),
            other => Err(ConnectedError::Protocol(format!(
                "unexpected server RPC response: {other:?}"
            ))),
        }
    }

    fn trusted_fingerprint_for_device(&self, device_id: &str) -> Result<String> {
        let matches: Vec<_> = self
            .key_store
            .read()
            .get_trusted_peers()
            .into_iter()
            .filter(|peer| peer.device_id.as_deref() == Some(device_id))
            .collect();
        match matches.len() {
            0 => Err(ConnectedError::PeerNotTrusted),
            1 => Ok(matches
                .into_iter()
                .next()
                .expect("checked length")
                .fingerprint),
            _ => Err(ConnectedError::PairingFailed(format!(
                "Multiple trusted identities claim device '{device_id}'"
            ))),
        }
    }

    async fn fetch_server_rpc(
        &self,
        expected_fingerprint: &str,
        target_ip: IpAddr,
        target_port: u16,
        request: crate::server::ServerRequest,
    ) -> Result<crate::server::ServerResponse> {
        let addr = SocketAddr::new(target_ip, target_port);
        let connection = self
            .dial_for_file_send(addr, Some(expected_fingerprint))
            .await?;
        let (mut send, mut recv) =
            tokio::time::timeout(Duration::from_secs(10), connection.open_bi())
                .await
                .map_err(|_| {
                    ConnectedError::Timeout("opening server RPC stream timed out".into())
                })??;
        send.write_all(&[QuicTransport::STREAM_TYPE_NODE]).await?;
        crate::server::write_server_request(
            &mut send,
            &crate::server::ServerRpcRequest::new(request),
        )
        .await?;
        let response = tokio::time::timeout(
            Duration::from_secs(15),
            crate::server::read_server_response(&mut recv),
        )
        .await
        .map_err(|_| ConnectedError::Timeout("server RPC response timed out".into()))??;
        let _ = send.finish();
        response.into_result()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ConnectedEvent> {
        self.event_tx.subscribe()
    }

    pub fn local_device(&self) -> Device {
        let mut device = self.local_device.clone();
        device.name = self.local_name.read().clone();
        device
    }

    pub fn get_discovered_devices(&self) -> Vec<Device> {
        self.discovery.get_discovered_devices()
    }

    pub fn clear_discovered_devices(&self) {
        let _ = self.discovery.clear_discovered_devices();
    }

    /// Lightweight discovery refresh: clears the local device list, restarts
    /// the mDNS browse query, and re-announces ourselves once.
    pub fn rename_local_device(&self, new_name: String) -> Result<()> {
        let trimmed_name = new_name.trim();
        if trimmed_name.is_empty() {
            return Err(ConnectedError::InitializationError(
                "Device name cannot be empty".to_string(),
            ));
        }

        let updated_name = trimmed_name.to_string();
        let current_name = self.local_name.read().clone();
        if current_name == updated_name {
            return Ok(());
        }

        *self.local_name.write() = updated_name.clone();
        self.discovery.update_local_name(updated_name.clone())?;

        info!(
            "Updated local device name from '{}' to '{}'",
            current_name, updated_name
        );
        Ok(())
    }

    /// Update the directory where incoming file transfers are saved.
    pub fn set_download_dir(&self, path: PathBuf) -> Result<()> {
        if !path.exists() {
            std::fs::create_dir_all(&path).map_err(ConnectedError::Io)?;
        }
        info!("Download directory changed to: {}", path.display());
        *self.download_dir.write() = path;
        Ok(())
    }

    /// Get the current download directory.
    pub fn get_download_dir(&self) -> PathBuf {
        self.download_dir.read().clone()
    }

    pub fn refresh_discovery(&self) {
        info!("Refreshing discovery — clearing devices, restarting browse, and re-announcing");
        let removed_ids = self.discovery.clear_discovered_devices();
        for id in removed_ids {
            let _ = self.event_tx.send(ConnectedEvent::DeviceLost(id));
        }

        if let Err(e) = self.discovery.restart_browse() {
            warn!(
                "Failed to restart mDNS browse during discovery refresh: {}",
                e
            );
        }

        if let Err(e) = self.discovery.announce() {
            warn!("Failed to re-announce during discovery refresh: {}", e);
        }
    }

    pub fn inject_proximity_device(
        &self,
        device_id: String,
        device_name: String,
        device_type: DeviceType,
        ip: IpAddr,
        port: u16,
    ) -> Result<()> {
        if device_id == self.local_device.id {
            return Ok(());
        }

        let device = Device::new(device_id, device_name, ip, port, device_type);
        if let Some(event) = self
            .discovery
            .upsert_device_endpoint(device, DiscoverySource::Discovered)
        {
            match event {
                DiscoveryEvent::DeviceFound(d) => {
                    let _ = self.event_tx.send(ConnectedEvent::DeviceFound(d));
                }
                DiscoveryEvent::DeviceLost(id) => {
                    let _ = self.event_tx.send(ConnectedEvent::DeviceLost(id));
                }
                DiscoveryEvent::Error(msg) => {
                    let _ = self
                        .event_tx
                        .send(ConnectedEvent::Error(format!("Discovery error: {}", msg)));
                }
            }
        }

        Ok(())
    }

    /// Set the WiFi Aware endpoint for IPv6 link-local connections.
    /// This is called from the FFI layer when a WiFi Aware data path is established.
    pub fn set_aware_endpoint(
        &self,
        socket: std::net::UdpSocket,
        peer_ipv6: Option<Ipv6Addr>,
        peer_scope_id: u32,
    ) -> Result<()> {
        self.transport
            .set_aware_endpoint(socket, peer_ipv6, peer_scope_id)?;
        Ok(())
    }

    pub fn get_fingerprint(&self) -> String {
        self.key_store.read().fingerprint()
    }

    pub fn set_pairing_mode(&self, enabled: bool) {
        // Cancel any existing pairing mode timeout
        if let Some(handle) = self.pairing_mode_handle.write().take() {
            handle.abort();
        }

        self.key_store.write().set_pairing_mode(enabled);
        let _ = self
            .event_tx
            .send(ConnectedEvent::PairingModeChanged(enabled));

        // If enabling, set up auto-disable timer
        if enabled {
            let key_store = self.key_store.clone();
            let event_tx = self.event_tx.clone();
            let handle = tokio::spawn(async move {
                tokio::time::sleep(PAIRING_MODE_TIMEOUT).await;
                key_store.write().set_pairing_mode(false);
                let _ = event_tx.send(ConnectedEvent::PairingModeChanged(false));
                info!("Pairing mode automatically disabled after timeout");
            });
            *self.pairing_mode_handle.write() = Some(handle);
        }
    }

    pub fn set_pairing_mode_persistent(&self, enabled: bool) {
        if let Some(handle) = self.pairing_mode_handle.write().take() {
            handle.abort();
        }

        self.key_store.write().set_pairing_mode(enabled);
        let _ = self
            .event_tx
            .send(ConnectedEvent::PairingModeChanged(enabled));
    }

    pub fn register_filesystem_provider(
        &self,
        provider: Box<dyn crate::filesystem::FilesystemProvider>,
    ) {
        *self.fs_provider.write() = Some(provider);
    }

    pub async fn fs_list_dir(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        path: String,
    ) -> Result<Vec<crate::filesystem::FsEntry>> {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        let req = FilesystemMessage::ListDirRequest { path };
        send_fs_message(&mut send, &req, peer_version).await?;

        let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

        match resp {
            FilesystemMessage::ListDirResponse { entries } => Ok(entries),
            FilesystemMessage::Error { message } => Err(ConnectedError::Protocol(message)),
            _ => Err(ConnectedError::Protocol("Unexpected response".to_string())),
        }
    }

    pub async fn fs_download_file(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        remote_path: String,
        local_path: PathBuf,
    ) -> Result<u64> {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};
        use tokio::io::AsyncWriteExt;

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        // 1. Get Metadata to know size (optional, but good for allocation or progress)
        let meta_req = FilesystemMessage::GetMetadataRequest {
            path: remote_path.clone(),
        };
        send_fs_message(&mut send, &meta_req, peer_version).await?;
        let meta_resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

        let file_size = match meta_resp {
            FilesystemMessage::GetMetadataResponse { entry } => entry.size,
            FilesystemMessage::Error { message } => return Err(ConnectedError::Protocol(message)),
            _ => {
                return Err(ConnectedError::Protocol(
                    "Unexpected metadata response".to_string(),
                ));
            }
        };

        // Create local file through the hardened path helper (see its docs).
        let mut file = open_hardened_download_file(&local_path).await?;

        let mut offset = 0u64;
        // Keep chunk size within the strictest known provider limit (desktop: 4MB).
        let chunk_size = 4 * 1024 * 1024; // 4MB chunks

        while offset < file_size {
            let size = std::cmp::min(chunk_size, file_size - offset);
            let req = FilesystemMessage::ReadFileRequest {
                path: remote_path.clone(),
                offset,
                size,
            };
            send_fs_message(&mut send, &req, peer_version).await?;

            let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

            match resp {
                FilesystemMessage::ReadFileResponse { data } => {
                    if data.is_empty() {
                        let _ = tokio::fs::remove_file(&local_path).await;
                        return Err(ConnectedError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected EOF while receiving file data",
                        )));
                    }
                    file.write_all(&data).await.map_err(ConnectedError::Io)?;
                    offset += data.len() as u64;
                }
                FilesystemMessage::Error { message } => {
                    let _ = tokio::fs::remove_file(&local_path).await;
                    return Err(ConnectedError::Protocol(message));
                }
                _ => {
                    let _ = tokio::fs::remove_file(&local_path).await;
                    return Err(ConnectedError::Protocol("Unexpected response".to_string()));
                }
            }
        }

        if offset != file_size {
            let _ = tokio::fs::remove_file(&local_path).await;
            return Err(ConnectedError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file download incomplete",
            )));
        }

        file.flush().await.map_err(ConnectedError::Io)?;
        Ok(offset)
    }

    /// Fetch metadata (including size) for a remote file.
    pub async fn fs_get_metadata(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        remote_path: String,
    ) -> Result<crate::filesystem::FsEntry> {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        let req = FilesystemMessage::GetMetadataRequest { path: remote_path };
        send_fs_message(&mut send, &req, peer_version).await?;
        let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;
        match resp {
            FilesystemMessage::GetMetadataResponse { entry } => Ok(entry),
            FilesystemMessage::Error { message } => Err(ConnectedError::Protocol(message)),
            _ => Err(ConnectedError::Protocol(
                "Unexpected metadata response".to_string(),
            )),
        }
    }

    /// Stream `size` bytes starting at `offset` from a remote file into `writer`.
    ///
    /// Used by the desktop's localhost HTTP range proxy so external media
    /// players can start playing immediately and seek without waiting for a
    /// full download.
    pub async fn fs_stream_range<W>(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        remote_path: String,
        offset: u64,
        size: u64,
        writer: &mut W,
    ) -> Result<u64>
    where
        W: tokio::io::AsyncWrite + Unpin + Send,
    {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};
        use tokio::io::AsyncWriteExt;

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        let chunk_size = 4 * 1024 * 1024u64;
        let end = offset.saturating_add(size);
        let mut position = offset;
        let mut written = 0u64;

        while position < end {
            let requested = std::cmp::min(chunk_size, end - position);
            let req = FilesystemMessage::ReadFileRequest {
                path: remote_path.clone(),
                offset: position,
                size: requested,
            };
            send_fs_message(&mut send, &req, peer_version).await?;
            let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

            match resp {
                FilesystemMessage::ReadFileResponse { data } => {
                    if data.is_empty() {
                        return Err(ConnectedError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected EOF while streaming file data",
                        )));
                    }
                    let data = if data.len() as u64 > requested {
                        &data[..requested as usize]
                    } else {
                        &data[..]
                    };
                    writer.write_all(data).await.map_err(ConnectedError::Io)?;
                    position += data.len() as u64;
                    written += data.len() as u64;
                }
                FilesystemMessage::Error { message } => {
                    return Err(ConnectedError::Protocol(message));
                }
                _ => {
                    return Err(ConnectedError::Protocol(
                        "Unexpected response while streaming file data".to_string(),
                    ));
                }
            }
        }

        writer.flush().await.map_err(ConnectedError::Io)?;
        Ok(written)
    }

    /// Download a file with progress callback
    pub async fn fs_download_file_with_progress<F>(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        remote_path: String,
        local_path: PathBuf,
        progress_callback: F,
    ) -> Result<u64>
    where
        F: Fn(u64, u64) + Send + Sync,
    {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};
        use tokio::io::AsyncWriteExt;

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        // Get metadata to know total size
        let meta_req = FilesystemMessage::GetMetadataRequest {
            path: remote_path.clone(),
        };
        send_fs_message(&mut send, &meta_req, peer_version).await?;
        let meta_resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

        let file_size = match meta_resp {
            FilesystemMessage::GetMetadataResponse { entry } => entry.size,
            FilesystemMessage::Error { message } => return Err(ConnectedError::Protocol(message)),
            _ => {
                return Err(ConnectedError::Protocol(
                    "Unexpected metadata response".to_string(),
                ));
            }
        };

        // Report initial progress
        progress_callback(0, file_size);

        // Create local file through the hardened path helper (see its docs).
        let mut file = open_hardened_download_file(&local_path).await?;

        let mut offset = 0u64;
        // Keep chunk size within the strictest known provider limit (desktop: 4MB).
        let chunk_size = 4 * 1024 * 1024; // 4MB chunks

        while offset < file_size {
            let size = std::cmp::min(chunk_size, file_size - offset);
            let req = FilesystemMessage::ReadFileRequest {
                path: remote_path.clone(),
                offset,
                size,
            };
            send_fs_message(&mut send, &req, peer_version).await?;

            let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

            match resp {
                FilesystemMessage::ReadFileResponse { data } => {
                    if data.is_empty() {
                        let _ = tokio::fs::remove_file(&local_path).await;
                        return Err(ConnectedError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected EOF while receiving file data",
                        )));
                    }
                    file.write_all(&data).await.map_err(ConnectedError::Io)?;
                    offset += data.len() as u64;
                    progress_callback(offset, file_size);
                }
                FilesystemMessage::Error { message } => {
                    let _ = tokio::fs::remove_file(&local_path).await;
                    return Err(ConnectedError::Protocol(message));
                }
                _ => {
                    let _ = tokio::fs::remove_file(&local_path).await;
                    return Err(ConnectedError::Protocol("Unexpected response".to_string()));
                }
            }
        }

        if offset != file_size {
            let _ = tokio::fs::remove_file(&local_path).await;
            return Err(ConnectedError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "file download incomplete",
            )));
        }

        file.flush().await.map_err(ConnectedError::Io)?;
        Ok(offset)
    }

    /// Download a folder by recursively downloading all files with progress
    pub async fn fs_download_folder_with_progress<F>(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        remote_path: String,
        local_path: PathBuf,
        progress_callback: F,
    ) -> Result<u64>
    where
        F: Fn(u64, u64, &str) + Send + Sync,
    {
        use std::sync::atomic::{AtomicU64, Ordering};

        // First, scan the folder to get total size and file list
        let (files, total_size) = self
            .scan_remote_folder(target_ip, target_port, &remote_path)
            .await?;

        if files.is_empty() {
            return Ok(0);
        }

        // Get the folder name from remote path to preserve it
        let folder_name = std::path::Path::new(&remote_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("folder");

        // Create local directory WITH the folder name
        let local_folder_path = local_path.join(folder_name);
        create_dir_all_no_symlinks(&local_folder_path).await?;

        // Get parent path of remote folder for calculating relative paths
        let remote_parent = std::path::Path::new(&remote_path)
            .parent()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();

        // Helper: sanitize a relative path from the remote peer to prevent path traversal.
        // Strips leading '/', removes '..' components, and verifies the result stays
        // inside `base_dir`.
        fn sanitize_relative_path(
            raw: &str,
            remote_parent: &str,
            base_dir: &std::path::Path,
        ) -> std::result::Result<String, ConnectedError> {
            use std::path::{Component, Path};

            let stripped = if remote_parent.is_empty() {
                raw.trim_start_matches('/').to_string()
            } else {
                raw.strip_prefix(remote_parent)
                    .unwrap_or(raw)
                    .trim_start_matches('/')
                    .to_string()
            };

            // Normalize separators before checking components so paths produced
            // by a Windows peer are checked consistently on every platform.
            let stripped = stripped.replace('\\', "/");

            // Normalize: keep only Normal components (reject ParentDir / RootDir / Prefix)
            let mut safe = std::path::PathBuf::new();
            for component in Path::new(&stripped).components() {
                match component {
                    Component::Normal(seg) => safe.push(seg),
                    Component::CurDir => {}
                    Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                        return Err(ConnectedError::Filesystem(
                            "Remote path contains unsafe components".to_string(),
                        ));
                    }
                }
            }

            if safe.as_os_str().is_empty() {
                return Err(ConnectedError::Filesystem(
                    "Remote path is empty after sanitization".to_string(),
                ));
            }

            // Final safety check: the joined path must still be inside base_dir
            let full = base_dir.join(&safe);
            // Use lexical check (canonicalize may fail for not-yet-created paths)
            if !full.starts_with(base_dir) {
                return Err(ConnectedError::Filesystem(format!(
                    "Path escapes target directory: {}",
                    safe.display()
                )));
            }

            Ok(safe.to_string_lossy().to_string())
        }

        // Pre-create all directories
        for (file_remote_path, _) in &files {
            let relative_path =
                sanitize_relative_path(file_remote_path, &remote_parent, &local_path)?;
            let local_file_path = local_path.join(&relative_path);
            if let Some(parent) = local_file_path.parent() {
                create_dir_all_no_symlinks(parent).await?;
            }
        }

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let bytes_downloaded = Arc::new(AtomicU64::new(0));
        let transport = self.transport.clone();

        // Keep concurrency bounded; this is deliberately conservative because
        // each stream allocates buffers and consumes a QUIC stream slot.
        const MAX_CONCURRENT_DOWNLOADS: usize = 8;
        let semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_DOWNLOADS));

        let download_tasks: Vec<_> = files
            .into_iter()
            .map(|(file_remote_path, file_size)| {
                let semaphore = semaphore.clone();
                let bytes_downloaded = bytes_downloaded.clone();
                let remote_parent = remote_parent.clone();
                let local_path = local_path.clone();
                let transport = transport.clone();

                async move {
                    let _permit = semaphore
                        .acquire()
                        .await
                        .map_err(|_| ConnectedError::Protocol("Semaphore closed".to_string()))?;

                    // Calculate relative path INCLUDING the folder name
                    // Sanitize to prevent path traversal from malicious remote paths
                    let relative_path =
                        sanitize_relative_path(&file_remote_path, &remote_parent, &local_path)?;
                    let local_file_path = local_path.join(&relative_path);

                    let file_name = local_file_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("unknown")
                        .to_string();

                    // Skip empty files
                    if file_size == 0 {
                        let _file = open_hardened_download_file(&local_file_path).await?;
                        return Ok::<(String, u64), ConnectedError>((file_name, 0));
                    }

                    // Download the file
                    let downloaded = Self::download_single_file(
                        &transport,
                        addr,
                        &file_remote_path,
                        file_size,
                        &local_file_path,
                        &bytes_downloaded,
                        peer_version,
                    )
                    .await?;

                    Ok((file_name, downloaded))
                }
            })
            .collect();

        // Run downloads and report progress
        let progress_callback = &progress_callback;
        let mut last_progress_report = std::time::Instant::now();

        let join_handles: Vec<_> = download_tasks
            .into_iter()
            .map(|task| tokio::spawn(task))
            .collect();

        // Poll progress while downloads are running
        loop {
            // Report progress less frequently to reduce overhead
            let current_bytes = bytes_downloaded.load(Ordering::Relaxed);
            if last_progress_report.elapsed() > Duration::from_millis(250) {
                progress_callback(current_bytes, total_size, "downloading...");
                last_progress_report = std::time::Instant::now();
            }

            // Check if all tasks are done
            let mut all_done = true;
            for handle in &join_handles {
                if !handle.is_finished() {
                    all_done = false;
                    break;
                }
            }

            if all_done {
                break;
            }

            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        // Collect results and check for errors
        for handle in join_handles {
            match handle.await {
                Ok(Ok((file_name, _))) => {
                    let current = bytes_downloaded.load(Ordering::Relaxed);
                    progress_callback(current, total_size, &file_name);
                }
                Ok(Err(e)) => return Err(e),
                Err(e) => {
                    return Err(ConnectedError::Protocol(format!(
                        "Download task panicked: {}",
                        e
                    )));
                }
            }
        }

        let final_bytes = bytes_downloaded.load(Ordering::Relaxed);
        progress_callback(final_bytes, total_size, "complete");
        Ok(final_bytes)
    }

    /// Download a single file - helper for parallel downloads
    async fn download_single_file(
        transport: &QuicTransport,
        addr: SocketAddr,
        remote_path: &str,
        file_size: u64,
        local_path: &std::path::Path,
        bytes_counter: &Arc<std::sync::atomic::AtomicU64>,
        peer_version: u32,
    ) -> Result<u64> {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};
        use std::sync::atomic::Ordering;
        use tokio::io::AsyncWriteExt;

        let (mut send, mut recv) = transport.open_stream(addr, STREAM_TYPE_FS).await?;

        let mut file = open_hardened_download_file(local_path).await?;

        let mut offset = 0u64;
        // Keep chunk size within the strictest known provider limit (desktop: 4MB).
        let chunk_size = 4 * 1024 * 1024; // 4MB chunks

        while offset < file_size {
            let size = std::cmp::min(chunk_size, file_size - offset);
            let req = FilesystemMessage::ReadFileRequest {
                path: remote_path.to_string(),
                offset,
                size,
            };
            send_fs_message(&mut send, &req, peer_version).await?;

            let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

            match resp {
                FilesystemMessage::ReadFileResponse { data } => {
                    if data.is_empty() && offset < file_size {
                        let _ = tokio::fs::remove_file(local_path).await;
                        return Err(ConnectedError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "unexpected EOF while receiving file data",
                        )));
                    }
                    let data_len = data.len() as u64;
                    let remaining = file_size - offset;
                    if data_len > remaining {
                        let _ = tokio::fs::remove_file(local_path).await;
                        return Err(ConnectedError::Protocol(
                            "Remote peer returned more data than requested".to_string(),
                        ));
                    }
                    file.write_all(&data).await.map_err(ConnectedError::Io)?;
                    offset += data_len;
                    bytes_counter.fetch_add(data_len, Ordering::Relaxed);
                }
                FilesystemMessage::Error { message } => {
                    let _ = tokio::fs::remove_file(local_path).await;
                    return Err(ConnectedError::Protocol(message));
                }
                _ => {
                    let _ = tokio::fs::remove_file(local_path).await;
                    return Err(ConnectedError::Protocol("Unexpected response".to_string()));
                }
            }
        }

        file.flush().await.map_err(ConnectedError::Io)?;
        Ok(offset)
    }

    /// Recursively scan a remote folder to get all files and total size
    async fn scan_remote_folder(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        path: &str,
    ) -> Result<(Vec<(String, u64)>, u64)> {
        use crate::filesystem::FsEntryType;

        // Limits to prevent enumeration DoS from a malicious peer that returns
        // huge directory listings or deeply nested structures.
        const MAX_FILES: usize = 50_000;
        const MAX_DEPTH: usize = 64;
        // Directories are attacker-controlled in breadth (each listing can
        // inject thousands of fake subdirs), so cap the total number of
        // ListDir round-trips too — depth alone bounds nothing.
        const MAX_DIRS_SCANNED: usize = 5_000;

        let mut files = Vec::new();
        let mut total_size = 0u64;
        let mut dirs_scanned = 0usize;
        // Each entry is (path, current_depth)
        let mut dirs_to_scan: Vec<(String, usize)> = vec![(path.to_string(), 0)];

        while let Some((dir_path, depth)) = dirs_to_scan.pop() {
            if depth >= MAX_DEPTH {
                return Err(ConnectedError::Filesystem(format!(
                    "Remote folder exceeds maximum depth of {}",
                    MAX_DEPTH
                )));
            }

            if dirs_scanned >= MAX_DIRS_SCANNED {
                return Err(ConnectedError::Filesystem(format!(
                    "Remote folder exceeds maximum directory limit of {}",
                    MAX_DIRS_SCANNED
                )));
            }
            dirs_scanned += 1;

            let entries = self
                .fs_list_dir(target_ip, target_port, dir_path.clone())
                .await?;

            for entry in entries {
                match entry.entry_type {
                    FsEntryType::File => {
                        if files.len() >= MAX_FILES {
                            return Err(ConnectedError::Filesystem(format!(
                                "Remote folder exceeds maximum file limit of {}",
                                MAX_FILES
                            )));
                        }
                        files.push((entry.path, entry.size));
                        total_size = total_size.checked_add(entry.size).ok_or_else(|| {
                            ConnectedError::Filesystem(
                                "Remote folder size exceeds supported range".to_string(),
                            )
                        })?;
                    }
                    FsEntryType::Directory => {
                        dirs_to_scan.push((entry.path, depth + 1));
                    }
                    _ => {}
                }
            }
        }

        Ok((files, total_size))
    }

    pub async fn fs_get_thumbnail(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        path: String,
    ) -> Result<Vec<u8>> {
        use crate::filesystem::{FilesystemMessage, STREAM_TYPE_FS};

        let addr = SocketAddr::new(target_ip, target_port);
        let peer_version = self.peer_version_for_endpoint(target_ip, target_port);
        let (mut send, mut recv) = self.transport.open_stream(addr, STREAM_TYPE_FS).await?;

        let req = FilesystemMessage::GetThumbnailRequest { path };
        send_fs_message(&mut send, &req, peer_version).await?;

        let resp: FilesystemMessage = recv_fs_message(&mut recv).await?;

        match resp {
            FilesystemMessage::GetThumbnailResponse { data } => Ok(data),
            FilesystemMessage::Error { message } => Err(ConnectedError::Protocol(message)),
            _ => Err(ConnectedError::Protocol("Unexpected response".to_string())),
        }
    }

    pub fn is_pairing_mode(&self) -> bool {
        self.key_store.read().is_pairing_mode()
    }

    pub fn accept_file_transfer(&self, transfer_id: &str) -> Result<()> {
        let sender = self.pending_transfers.write().remove(transfer_id);
        if let Some(tx) = sender {
            let _ = tx.send(true);
            Ok(())
        } else {
            Err(ConnectedError::Protocol(format!(
                "No pending transfer with id: {}",
                transfer_id
            )))
        }
    }

    pub fn reject_file_transfer(&self, transfer_id: &str) -> Result<()> {
        let sender = self.pending_transfers.write().remove(transfer_id);
        if let Some(tx) = sender {
            let _ = tx.send(false);
            Ok(())
        } else {
            Err(ConnectedError::Protocol(format!(
                "No pending transfer with id: {}",
                transfer_id
            )))
        }
    }

    pub async fn reject_pairing(&self, device_id: &str) -> Result<()> {
        self.end_pairing(device_id, "rejected").await
    }

    pub async fn cancel_pairing(&self, device_id: &str) -> Result<()> {
        self.end_pairing(device_id, "cancelled").await
    }

    /// Reject an incoming pairing request by its **authenticated**
    /// fingerprint — the identity shown in the prompt.
    ///
    /// Security: `reject_pairing`/`cancel_pairing` resolve targets by a
    /// peer-claimed `device_id`, which any LAN impostor can duplicate. When
    /// two pending requests claim the same id, id-keyed rejection would clear
    /// (and notify) the wrong one — or both. Fingerprint-keyed rejection acts
    /// on exactly the request the user saw.
    pub async fn reject_pairing_fingerprint(&self, fingerprint: &str) -> Result<()> {
        self.end_pairing_fingerprint(fingerprint, "rejected").await
    }

    /// Cancel an incoming pairing request by its authenticated fingerprint.
    pub async fn cancel_pairing_fingerprint(&self, fingerprint: &str) -> Result<()> {
        self.end_pairing_fingerprint(fingerprint, "cancelled").await
    }

    /// Approve an incoming pairing request by its **authenticated**
    /// fingerprint and send the trust confirmation to the address the request
    /// arrived from.
    ///
    /// This is the headless-safe counterpart to calling [`Self::trust_device`]
    /// followed by [`Self::send_trust_confirmation`] with a discovered address.
    /// It does not depend on mDNS: the listening endpoint recorded with the
    /// pending request is used. `device_id` and `name` are peer-claimed
    /// metadata only and never authorize the pairing; the fingerprint does.
    pub async fn approve_pairing_fingerprint(
        &self,
        fingerprint: &str,
        device_id: Option<String>,
        name: String,
    ) -> Result<()> {
        // Look up (and validate) the authenticated pending request before
        // changing trust state, so an expired/unknown fingerprint fails closed.
        let (claimed_device_id, incoming_addr, listening_port) = {
            let mut requests = self.pending_pairing_requests.write();
            requests
                .retain(|_, request| request.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
            match requests.get(fingerprint) {
                Some(record) => (record.device_id.clone(), record.addr, record.listening_port),
                None => {
                    return Err(ConnectedError::PairingFailed(
                        "Pairing request is no longer active".to_string(),
                    ));
                }
            }
        };

        let resolved_device_id = device_id.or(Some(claimed_device_id.clone()));
        let target_port = if listening_port != 0 {
            listening_port
        } else {
            // An unsolicited HandshakeAck carries no listening port. Fall back
            // to discovery by device id, never to the handshake's source port.
            self.discovery
                .get_discovered_devices()
                .into_iter()
                .find(|device| device.id == claimed_device_id)
                .map(|device| device.port)
                .filter(|port| *port != 0)
                .ok_or_else(|| {
                    ConnectedError::PairingFailed(
                        "Cannot confirm pairing: peer listening port is unknown".to_string(),
                    )
                })?
        };

        let was_trusted = self.key_store.read().is_trusted(fingerprint);
        self.trust_device(fingerprint.to_string(), resolved_device_id, name)?;
        if let Err(error) = self
            .send_trust_confirmation(incoming_addr.ip(), target_port)
            .await
        {
            // The confirmation could not be delivered. Do not leave a
            // one-sided trust grant behind unless this identity was already
            // trusted before the call.
            if !was_trusted
                && let Err(rollback) = self.key_store.write().unpair_peer(fingerprint.to_string())
            {
                warn!(
                    "failed to roll back local trust after confirmation failure for {}: {}",
                    fingerprint, rollback
                );
            }
            return Err(error);
        }
        Ok(())
    }

    async fn end_pairing_fingerprint(&self, fingerprint: &str, reason: &str) -> Result<()> {
        // Resolve the exact connection behind the request from the pending
        // record itself: it is keyed by the connection's TLS fingerprint and
        // carries the address the Handshake arrived on. The claimed listening
        // port is only used for the courtesy note below.
        let (conn_addr, note_target) = {
            let mut requests = self.pending_pairing_requests.write();
            requests.retain(|_, r| r.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
            match requests.get(fingerprint) {
                Some(record) => (
                    Some(record.addr),
                    Some((record.addr.ip(), record.listening_port)),
                ),
                None => (None, None),
            }
        };

        if let Some((ip, port)) = note_target
            && port != 0
        {
            // Best-effort courtesy note so the peer drops its own pending
            // dial. Carries no trust authority: recipients re-derive pending
            // state from their connection fingerprint (see the remote
            // HandshakeReject handler), and the peer is — by definition — not
            // trusted yet, so the note must tolerate an unknown certificate.
            let _ = self
                .send_handshake_reject_allow_unknown(ip, port, Some(reason.to_string()))
                .await;
            // Wait briefly to ensure the note is transmitted before closing.
            tokio::time::sleep(Duration::from_millis(300)).await;
        }

        if let Some(conn_addr) = conn_addr {
            self.transport
                .invalidate_connection(&conn_addr, reason.as_bytes());
        }

        clear_pending_pairing_state(
            &self.pending_handshakes,
            &self.pending_pairing_requests,
            None,
            Some(fingerprint),
            None,
        );

        info!("Ended pairing with {fingerprint}: {reason}");
        Ok(())
    }

    async fn end_pairing(&self, device_id: &str, reason: &str) -> Result<()> {
        // Security: a `device_id` is unauthenticated claim data (mDNS TXT /
        // Handshake payloads) and multiple peers may claim the same id, so it
        // may never resolve connection targets. Clear the *outbound* dial we
        // initiated for this id (the pending entry records the id of the card
        // the user actually tapped), and resolve incoming requests by
        // fingerprint — by-id rejection is allowed only while unambiguous.
        self.pending_handshakes
            .write()
            .retain(|_, pending| pending.device_id.as_deref() != Some(device_id));

        let matches: Vec<String> = {
            let mut requests = self.pending_pairing_requests.write();
            requests.retain(|_, r| r.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
            requests
                .iter()
                .filter(|(_, r)| r.device_id == device_id)
                .map(|(fp, _)| fp.clone())
                .collect()
        };

        match matches.len() {
            0 => {
                info!("Ended pairing with {}: {}", device_id, reason);
                Ok(())
            }
            1 => self.end_pairing_fingerprint(&matches[0], reason).await,
            _ => Err(ConnectedError::PairingFailed(format!(
                "Ambiguous pairing request: multiple devices claim '{device_id}'. Reject by fingerprint instead."
            ))),
        }
    }

    pub async fn send_handshake_reject(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        reason: Option<String>,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        let (mut send, _recv) = match self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                warn!("Could not send handshake reject: {}", e);
                return Ok(());
            }
        };

        let msg = Message::HandshakeReject {
            device_id: self.local_device.id.clone(),
            reason,
        };

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(target_ip, target_port),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        if send.write_all(&len_bytes).await.is_err() || send.write_all(&data).await.is_err() {
            warn!(
                "Failed to write handshake reject to {}:{}",
                target_ip, target_port
            );
            return Ok(());
        }
        let _ = send.finish();

        info!("Sent handshake reject to {}:{}", target_ip, target_port);
        Ok(())
    }

    /// Like [`Self::send_handshake_reject`], but tolerates an unknown peer
    /// certificate: the note targets the (by definition not-yet-trusted) peer
    /// whose pairing request is being rejected. Tight TLS would refuse to
    /// reach it. The message carries no trust authority — recipients re-derive
    /// pending state from their own connection fingerprint.
    async fn send_handshake_reject_allow_unknown(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        reason: Option<String>,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        let (mut send, _recv) = match self
            .transport
            .open_stream_allow_unknown(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                warn!("Could not send handshake reject: {}", e);
                return Ok(());
            }
        };

        let msg = Message::HandshakeReject {
            device_id: self.local_device.id.clone(),
            reason,
        };

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(target_ip, target_port),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        if send.write_all(&len_bytes).await.is_err() || send.write_all(&data).await.is_err() {
            warn!(
                "Failed to write handshake reject to {}:{}",
                target_ip, target_port
            );
            return Ok(());
        }
        let _ = send.finish();

        info!("Sent handshake reject to {}:{}", target_ip, target_port);
        Ok(())
    }

    pub fn trust_device(
        &self,
        fingerprint: String,
        device_id: Option<String>,
        name: String,
    ) -> Result<()> {
        let may_trust =
            {
                let ks = self.key_store.read();
                ks.is_trusted(&fingerprint) || ks.is_unpaired(&fingerprint)
            } || has_pending_pairing_request(&self.pending_pairing_requests, &fingerprint);

        if !may_trust {
            return Err(ConnectedError::PairingFailed(
                "Pairing request is no longer active".to_string(),
            ));
        }

        // We don't have the device ID here usually unless we cached the handshake request.
        // For now, we trust by fingerprint. The ID can be updated later or passed if known.
        self.key_store
            .write()
            .trust_peer(fingerprint.clone(), device_id, Some(name))?;

        // The request is resolved — drop it. Otherwise the just-granted trust
        // would stay retrievable through the pending-request rollback in the
        // remote HandshakeReject handler, turning later forged rejections into
        // a trust-revocation oracle, and `may_trust` approval windows would
        // linger after the user already decided.
        self.pending_pairing_requests.write().remove(&fingerprint);
        Ok(())
    }

    pub fn is_device_trusted(&self, device_id: &str) -> bool {
        self.key_store
            .read()
            .get_trusted_peers()
            .iter()
            .any(|p| p.device_id.as_deref() == Some(device_id))
    }

    /// True only when the *authenticated* TLS fingerprint of a connecting peer
    /// is already trusted in our keystore.
    ///
    /// Security: UI layers must use this — never `is_device_trusted` — for any
    /// automatic (zero-interaction) accept path.  The `device_id` inside a
    /// Handshake message is unauthenticated: any LAN peer can claim the id of a
    /// device the user legitimately paired with, and that peer's own Handshake
    /// creates a valid pending pairing request keyed to the *attacker's*
    /// fingerprint.  Auto-accepting on the claimed id therefore lets an
    /// impostor activate its own request and silently gain trusted access.
    /// Keying the decision on the event's fingerprint is safe because a
    /// fingerprint can only already be trusted if the user approved it.
    pub fn is_fingerprint_trusted(&self, fingerprint: &str) -> bool {
        self.key_store.read().is_trusted(fingerprint)
    }

    /// Distinct fingerprints of every known peer that claims `device_id`.
    ///
    /// Security: pairing records store the id the user approved alongside the
    /// certificate fingerprint they approved it for. When both a live
    /// connection and this mapping disagree, the connection is an impostor:
    /// a `device_id` is broadcast metadata (mDNS TXT), not an identity.
    ///
    /// This deliberately includes `Unpaired` peers. Unpairing removes trust,
    /// not the authenticated identity binding: otherwise anyone could claim a
    /// previously known device's id and become the target of its re-pairing
    /// attempt.
    fn known_fingerprints_for_device_id(&self, device_id: &str) -> Vec<String> {
        self.key_store
            .read()
            .known_fingerprints_for_device_id(device_id)
    }

    /// Non-dialing probe: true when a live connection is cached for the peer's
    /// listen address — whether we dialed it or accepted it inbound (including
    /// via a Hello/Handshake-registered alias). Powers the peer warmer and
    /// lets UIs distinguish "no path" from "peer offline" without dialing.
    pub fn has_live_connection(&self, target_ip: IpAddr, target_port: u16) -> bool {
        self.transport
            .has_live_connection(&SocketAddr::new(target_ip, target_port))
    }

    /// Drop the cached connection for a peer's listen address, if any.
    /// The underlying QUIC connection is closed, so both the direct entry
    /// and any alias pointing at the same connection object go stale (closed
    /// entries are pruned on next access).
    pub fn invalidate_connection(&self, target_ip: IpAddr, target_port: u16) {
        self.transport.invalidate_connection(
            &SocketAddr::new(target_ip, target_port),
            QuicTransport::CLOSE_REASON_STALE,
        );
    }

    pub fn is_device_unpaired(&self, device_id: &str) -> bool {
        self.key_store
            .read()
            .get_all_known_peers()
            .iter()
            .any(|p| p.device_id.as_deref() == Some(device_id) && p.status == PeerStatus::Unpaired)
    }

    /// True when we ever blocked a peer with this device id. Fingerprint-only
    /// blocks (blocked before the id was known) are enforced independently by
    /// the transport's certificate verifiers.
    pub fn is_device_blocked(&self, device_id: &str) -> bool {
        self.key_store
            .read()
            .get_blocked_peers()
            .iter()
            .any(|p| p.device_id.as_deref() == Some(device_id))
    }

    pub fn get_trusted_peers(&self) -> Vec<crate::security::PeerInfo> {
        self.key_store.read().get_trusted_peers()
    }

    fn peer_version_for_endpoint(&self, ip: IpAddr, port: u16) -> u32 {
        self.discovery.get_version_for_endpoint(ip, port)
    }

    pub async fn send_ping(&self, target_ip: IpAddr, target_port: u16) -> Result<u64> {
        let addr = SocketAddr::new(target_ip, target_port);
        let rtt = self
            .transport
            .send_ping(addr, self.peer_version_for_endpoint(target_ip, target_port))
            .await?;
        Ok(rtt.as_millis() as u64)
    }

    pub async fn send_handshake(&self, target_ip: IpAddr, target_port: u16) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        // Security: we intentionally do NOT flip the global pairing mode here.
        // The outbound handshake connects via `connect_allow_unknown`
        // (see send_handshake_internal), which tolerates unknown peer
        // certificates for this connection only — previously this method
        // enabled global pairing mode for 120 s on every attempt and never
        // restored the user's prior choice.

        let target_device_id = self
            .discovery
            .get_discovered_devices()
            .into_iter()
            .find(|device| device.ip_addr() == Some(target_ip) && device.port == target_port)
            .or_else(|| {
                self.discovery
                    .get_discovered_devices()
                    .into_iter()
                    .find(|device| device.ip_addr() == Some(target_ip))
            })
            .map(|device| device.id);

        // Track this as a pending handshake so we can auto-trust acks even if pairing mode times out.
        // The fingerprint is initially None and will be filled in by send_handshake_internal
        // once the TLS connection is established and the peer's cert is available.
        // Keyed by SocketAddr to support multiple peers behind same NAT.
        self.pending_handshakes.write().insert(
            addr,
            PendingHandshake {
                started_at: Instant::now(),
                fingerprint: None,
                device_id: target_device_id.clone(),
            },
        );

        // Try to send the handshake.
        // If the connection is stale, send_handshake_internal (specifically open_stream) will likely fail.
        // We catch that failure and retry once with a fresh connection.
        // We DO NOT wrap the entire call in a timeout because waiting for user approval takes time.

        let result = self.send_handshake_internal(addr).await;

        let result = match result {
            Ok(()) => Ok(()),
            Err(e) => {
                if !self.pending_handshakes.read().contains_key(&addr) {
                    return Err(ConnectedError::PairingFailed(
                        "Pairing cancelled".to_string(),
                    ));
                }

                // Check if this is a connection/IO error that warrants a retry with a fresh connection
                let should_retry =
                    matches!(e, ConnectedError::Connection(_) | ConnectedError::Io(_));

                let retried = if should_retry {
                    info!(
                        "Handshake failed to {}: {}, invalidating and retrying...",
                        addr, e
                    );

                    self.transport
                        .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    self.send_handshake_internal(addr).await
                } else {
                    Err(e)
                };

                match retried {
                    // Two shapes of "not paired in-line":
                    //  * the dial itself timed out (classic signature of a peer
                    //    whose host firewall denies inbound QUIC) — its warmer
                    //    dials us outbound on a schedule; wait for that reverse
                    //    path and pair over it instead of dialing into the
                    //    firewall;
                    //  * the request was already delivered but the human on the
                    //    other side has not approved yet — keep waiting for the
                    //    confirmation instead of giving up at the in-line
                    //    timeout (no re-send; that would reopen the prompt).
                    Err(ConnectedError::Timeout(_)) => {
                        let handshake_delivered = self
                            .pending_handshakes
                            .read()
                            .get(&addr)
                            .map(|pending| pending.fingerprint.is_some())
                            .unwrap_or(false);
                        self.await_reverse_path_and_retry(addr, handshake_delivered)
                            .await
                    }
                    other => other,
                }
            }
        };

        // Cleanup pending state
        match &result {
            Ok(()) | Err(ConnectedError::PairingFailed(_)) => {
                self.pending_handshakes.write().remove(&addr);
            }
            Err(ConnectedError::Timeout(_)) => {
                // Keep in pending_handshakes - background handler may receive ack later.
                // Security: late-ack auto-trust is bound to the fingerprint recorded
                // from our own dial's TLS, so only the endpoint we actually dialed
                // can ever resolve it; retention is still shortened to limit how
                // long a pairing the UI reported as failed can complete behind it.
                let pending = self.pending_handshakes.clone();
                let sock = addr;
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(120)).await; // 2 min cleanup
                    pending.write().remove(&sock);
                });
            }
            _ => {
                self.pending_handshakes.write().remove(&addr);
            }
        }

        result
    }

    /// Keep a pairing attempt alive after its in-line phase ended without
    /// trust. Two shapes:
    ///
    /// * `handshake_delivered == false` — the dial was dropped (classic
    ///   host-firewall signature): wait for the peer's own warmer to dial us
    ///   outbound, then send the handshake over that reverse path. The peer
    ///   registers the connection as a reverse-path alias when the
    ///   accompanying [`Message::Hello`] arrives, so this side reuses the
    ///   connection instead of dialing into the firewall.
    /// * `handshake_delivered == true` — the request reached the peer and it
    ///   is showing its approval dialog: keep waiting for the trust
    ///   confirmation without re-sending (a second Handshake would only
    ///   reopen the same prompt).
    ///
    /// The background handler resolves the pending handshake when the ack
    /// eventually arrives. Returns `Ok(())` whenever the peer ends up
    /// trusted, and a timeout error describing the dead end otherwise.
    async fn await_reverse_path_and_retry(
        &self,
        addr: SocketAddr,
        handshake_delivered: bool,
    ) -> Result<()> {
        let deadline = Instant::now() + PAIR_REVERSE_PATH_WAIT;
        if handshake_delivered {
            debug!(
                "Pairing handshake to {} is awaiting approval; waiting up to {:?} for the trust confirmation",
                addr, PAIR_REVERSE_PATH_WAIT
            );
        } else {
            debug!(
                "Pairing dial to {} failed; waiting up to {:?} for a reverse path",
                addr, PAIR_REVERSE_PATH_WAIT
            );
        }
        let mut sent_over_reverse_path = handshake_delivered;
        loop {
            // A late ack may have resolved the pairing through the background
            // handler while we were waiting.
            if self.pairing_resolved(addr).await {
                info!(
                    "Pairing with {} completed while waiting for a reverse path",
                    addr
                );
                return Ok(());
            }
            if !self.pending_handshakes.read().contains_key(&addr) {
                // No longer pending. The background handler now writes the
                // trust change *before* removing the pending entry, so the
                // re-check below normally succeeds immediately; the short
                // sleep only covers the race where the removal is observed
                // mid-write (e.g. a slow keystore save).
                tokio::time::sleep(Duration::from_millis(500)).await;
                if self.pairing_resolved(addr).await {
                    info!("Pairing with {} completed via background handler", addr);
                    return Ok(());
                }
                return Err(ConnectedError::PairingFailed(
                    "Pairing cancelled".to_string(),
                ));
            }

            if !sent_over_reverse_path && self.transport.has_live_connection(&addr) {
                sent_over_reverse_path = true;
                info!(
                    "Reverse path to {} appeared; sending pairing handshake over it",
                    addr
                );
                match self.send_handshake_internal(addr).await {
                    Ok(()) => return Ok(()),
                    Err(e) => debug!(
                        "Pairing over reverse path to {} did not complete in-line: {}",
                        addr, e
                    ),
                }
                continue;
            }

            if Instant::now() >= deadline {
                let reason = if sent_over_reverse_path {
                    "the pairing request was delivered but was not approved in time"
                } else {
                    "it did not answer a direct connection and no reverse path appeared"
                };
                return Err(ConnectedError::Timeout(format!(
                    "Could not pair with {}: {} (waited {:?}). If the device is nearby, try starting pairing from its side, or allow the app's UDP port (default {}) through its firewall.",
                    addr,
                    reason,
                    PAIR_REVERSE_PATH_WAIT,
                    crate::DEFAULT_QUIC_PORT
                )));
            }
            tokio::time::sleep(PAIR_REVERSE_PATH_POLL).await;
        }
    }

    /// True when the pending pairing toward `addr` has resolved into trust,
    /// as witnessed by a cryptographically bound identity: the fingerprint of
    /// the connection, or the fingerprint recorded in the pending entry when
    /// the pairing completed over a reverse-path connection.
    ///
    /// Security: do NOT resolve by the claimed `device_id`. The id is
    /// unauthenticated (any LAN peer can claim another device's id), so
    /// `is_device_trusted(id)` would let an impostor's in-flight pairing look
    /// complete merely because its claimed id belongs to a trusted device.
    async fn pairing_resolved(&self, addr: SocketAddr) -> bool {
        if let Some(fp) = self.transport.get_connection_fingerprint(addr).await {
            return self.key_store.read().is_trusted(&fp);
        }
        let pending_fp = self
            .pending_handshakes
            .read()
            .get(&addr)
            .and_then(|pending| pending.fingerprint.clone());
        if let Some(fp) = pending_fp {
            return self.key_store.read().is_trusted(&fp);
        }
        false
    }

    async fn send_handshake_internal(&self, addr: SocketAddr) -> Result<()> {
        // Scoped elevation: allow unknown peer certs for THIS connection only
        // instead of flipping global pairing mode (see send_handshake docs).
        let (mut send, mut recv) = self
            .transport
            .open_stream_allow_unknown(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        // Get fingerprint immediately after connecting, before the connection might close
        let peer_fingerprint = self.transport.get_connection_fingerprint(addr).await;
        if peer_fingerprint.is_none() {
            warn!(
                "Could not get peer fingerprint immediately after connecting to {}",
                addr
            );
        }

        // Security: device ids are broadcast (mDNS TXT) metadata. If the user
        // initiated pairing toward an already-known device, or a card was
        // poisoned to claim a known id, the certificate answering on the dialed
        // address must be the certificate already associated with that id —
        // otherwise "pairing" would silently redirect trust, files and
        // clipboard to an impostor. This applies to Unpaired peers as well:
        // unpairing removes trust, not the identity binding. Fail closed before
        // anything is recorded.
        let claimed_id = {
            self.pending_handshakes
                .read()
                .get(&addr)
                .and_then(|pending| pending.device_id.clone())
        };
        if let Some(id) = claimed_id {
            let known = self.known_fingerprints_for_device_id(&id);
            if known.len() > 1 {
                warn!(
                    "Refusing pairing to {}: multiple known certificates claim device id {id}",
                    addr
                );
                // Leave the pending entry removal to send_handshake's cleanup
                // so the specific error is not masked as "Pairing cancelled".
                return Err(ConnectedError::PairingFailed(format!(
                    "Identity conflict: multiple known certificates claim '{id}'. \
                     Remove the stale device records before pairing again."
                )));
            }
            if let Some(expected) = known.first() {
                match peer_fingerprint.as_deref() {
                    Some(fp) if fp == expected.as_str() => {}
                    Some(fp) => {
                        warn!(
                            "Refusing pairing to {}: device id {id} is known with a different certificate ({fp})",
                            addr
                        );
                        return Err(ConnectedError::PairingFailed(format!(
                            "Identity conflict: '{id}' is known with a different certificate. \
                             Remove the existing device record before pairing again."
                        )));
                    }
                    None => {
                        warn!(
                            "Refusing pairing to {}: could not verify the certificate for known device id {id}",
                            addr
                        );
                        return Err(ConnectedError::PairingFailed(format!(
                            "Identity conflict: could not verify the certificate for known device '{id}'."
                        )));
                    }
                }
            }
        }

        // Store the peer fingerprint in the pending handshake entry so the
        // background handler can verify it when auto-trusting acks/handshakes.
        if let Some(ref fp) = peer_fingerprint
            && let Some(entry) = self.pending_handshakes.write().get_mut(&addr)
        {
            entry.fingerprint = Some(fp.clone());
        }

        let msg = Message::Handshake {
            device_id: self.local_device.id.clone(),
            device_name: self.local_name.read().clone(),
            listening_port: self.local_device.port,
            protocol_version: crate::PROTOCOL_VERSION,
        };
        let peer_version = self.peer_version_for_endpoint(addr.ip(), addr.port());
        let data = if peer_version <= 2 {
            crate::codec::encode_v1_handshake(
                &self.local_device.id,
                &self.local_name.read(),
                self.local_device.port,
            )?
        } else {
            crate::codec::encode_message(&msg, peer_version)?
        };
        let len_bytes = (data.len() as u32).to_be_bytes();

        send.write_all(&len_bytes)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;

        // Wait for HandshakeAck with timeout, but also check if trust was established
        // via the background handler (trust confirmation on a different stream)
        let key_store = self.key_store.clone();
        let transport = self.transport.clone();
        let target_addr = addr;

        let ack_result = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            // First, try to read from the stream (the receiver might respond directly)
            let read_result: std::result::Result<Message, ConnectedError> = async {
                let mut len_buf = [0u8; 4];
                recv.read_exact(&mut len_buf).await?;
                let msg_len = u32::from_be_bytes(len_buf) as usize;
                if msg_len > MAX_MESSAGE_SIZE {
                    return Err(ConnectedError::Protocol("Message too large".to_string()));
                }
                // Chunked read: bound memory to bytes actually received.
                let data = QuicTransport::read_chunked(&mut recv, msg_len).await?;
                let (response, _) = crate::codec::decode_message(&data)?;
                Ok(response)
            }
            .await;

            match read_result {
                Ok(msg) => return Ok(msg),
                Err(e) => {
                    // Distinguish connection-level failures (TLS rejection, connection
                    // closed) from stream-level events (receiver closed the stream to
                    // show a pairing dialog).  If the QUIC connection itself is gone,
                    // there is no point entering the polling loop — the remote device
                    // will never send a trust confirmation on this connection.
                    let connection_lost = match &e {
                        ConnectedError::QuicRead(read_exact_err) => {
                            matches!(
                                read_exact_err,
                                quinn::ReadExactError::ReadError(quinn::ReadError::ConnectionLost(
                                    _
                                ))
                            )
                        }
                        ConnectedError::QuicReadChunk(quinn::ReadError::ConnectionLost(_)) => true,
                        ConnectedError::QuicConnection(_) => true,
                        _ => false,
                    };

                    if connection_lost {
                        let err_str = e.to_string();
                        warn!(
                            "Connection lost during handshake to {}: {}",
                            target_addr, err_str
                        );

                        let user_msg = if err_str.contains("pairing mode")
                            || err_str.contains("Unknown client")
                        {
                            "Remote device rejected the connection — \
                             enable pairing mode on the remote device and try again."
                                .to_string()
                        } else {
                            format!("Connection lost during handshake: {}", err_str)
                        };

                        return Err(ConnectedError::PairingFailed(user_msg));
                    }

                    // Stream closed but connection still alive — this is expected
                    // when the receiver shows a pairing dialog.  The receiver will
                    // send trust confirmation on a NEW stream; poll periodically.
                    info!(
                        "Stream closed (receiver likely showing pairing dialog), \
                         waiting for trust confirmation: {}",
                        e
                    );
                }
            }

            // Stream closed - now poll periodically to check if trusted via background handler
            let check_interval = Duration::from_millis(500);
            let start = std::time::Instant::now();
            let pending_handshakes = self.pending_handshakes.clone();

            loop {
                // Wait before checking
                tokio::time::sleep(check_interval).await;

                // Check if we are still pending
                // If we are NOT pending, it means the background handler processed an Ack or Reject
                let is_pending = pending_handshakes.read().contains_key(&target_addr);

                // Check if we've been trusted via background handler
                // We check trust first to handle the Ack case
                let current_fingerprint = transport.get_connection_fingerprint(target_addr).await;

                // Use captured fingerprint or current one
                let fp_to_check = current_fingerprint.or(peer_fingerprint.clone());

                if let Some(fp) = fp_to_check {
                    let ks = key_store.read();
                    if ks.is_trusted(&fp) {
                        // Get actual device info from trusted peers
                        let peer_info = ks
                            .get_trusted_peers()
                            .iter()
                            .find(|p| p.fingerprint == fp)
                            .cloned();
                        drop(ks);

                        let (dev_id, dev_name) = if let Some(info) = peer_info {
                            (
                                info.device_id.unwrap_or_else(|| "unknown".to_string()),
                                info.name.unwrap_or_else(|| "Unknown Device".to_string()),
                            )
                        } else {
                            ("already-trusted".to_string(), "Already Trusted".to_string())
                        };

                        info!("Peer trusted via background handler");
                        let protocol_version = self.discovery.get_device_version(&dev_id);
                        return Ok(Message::HandshakeAck {
                            device_id: dev_id,
                            device_name: dev_name,
                            protocol_version,
                        });
                    }
                }

                if !is_pending {
                    // Not pending and not trusted -> Rejected
                    info!("Pending handshake cleared but not trusted - assuming Rejected");
                    return Err(ConnectedError::PairingFailed(
                        "Pairing rejected".to_string(),
                    ));
                }

                // Check if overall timeout exceeded
                if start.elapsed() >= HANDSHAKE_TIMEOUT - check_interval {
                    return Err(ConnectedError::Timeout("Handshake timeout".to_string()));
                }
            }
        })
        .await;

        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        match ack_result {
            Ok(Ok(Message::HandshakeAck {
                device_id,
                device_name,
                protocol_version,
            })) => {
                // Emit DeviceFound to refresh UI with trusted status
                let resolved_type = self
                    .discovery
                    .get_device_by_id(&device_id)
                    .map(|d| d.device_type)
                    .unwrap_or(DeviceType::Unknown);
                let device = Device::new_with_version(
                    device_id.clone(),
                    device_name.clone(),
                    addr.ip(),
                    addr.port(),
                    resolved_type,
                    protocol_version,
                );
                let _ = self.event_tx.send(ConnectedEvent::DeviceFound(device));

                // If already trusted via background handler, just return success
                if device_id == "already-trusted" {
                    info!("Pairing completed (via background trust confirmation)");
                    return Ok(());
                }

                // Use the fingerprint we captured at the start of the handshake
                // This is more reliable than trying to get it after the ack
                let fingerprint = if peer_fingerprint.is_some() {
                    peer_fingerprint.clone()
                } else {
                    // Fallback: try to get it again (might work if connection still open)
                    warn!("Using fallback fingerprint lookup for {}", addr);
                    self.transport.get_connection_fingerprint(addr).await
                };

                if let Some(fp) = fingerprint {
                    self.key_store.write().trust_peer(
                        fp,
                        Some(device_id.clone()),
                        Some(device_name.clone()),
                    )?;
                    info!("Pairing completed with {} ({})", device_name, device_id);

                    // Notify UI
                    let resolved_type = self
                        .discovery
                        .get_device_by_id(&device_id)
                        .map(|d| d.device_type)
                        .unwrap_or(DeviceType::Unknown);
                    let device = Device::new_with_version(
                        device_id,
                        device_name,
                        addr.ip(),
                        addr.port(),
                        resolved_type,
                        protocol_version,
                    );
                    let _ = self.event_tx.send(ConnectedEvent::DeviceFound(device));
                } else {
                    error!("Failed to get fingerprint for {}, trust not saved!", addr);
                    return Err(ConnectedError::PairingFailed(
                        "Could not obtain peer fingerprint".to_string(),
                    ));
                }
                Ok(())
            }
            Ok(Ok(_)) => Err(ConnectedError::PairingFailed(
                "Unexpected response".to_string(),
            )),
            // Preserve the inner variant: a Timeout here is the ack-wait
            // deadline ("delivered, waiting for approval") and callers must be
            // able to tell it apart from an outright rejection, which keeps
            // the pending entry removed.
            Ok(Err(e)) => Err(e),
            Err(_) => {
                // Final check - maybe trust was established just before timeout
                if let Some(fp) = self.transport.get_connection_fingerprint(addr).await
                    && self.key_store.read().is_trusted(&fp)
                {
                    info!("Pairing completed (trust established at timeout boundary)");
                    return Ok(());
                }
                Err(ConnectedError::Timeout("Handshake timeout".to_string()))
            }
        }
    }

    /// Dial a discovered peer (if no live connection exists) and send it a
    /// lightweight [`Message::Hello`] so it registers our listen address as a
    /// connection alias — a "warmed" reverse path.
    ///
    /// Why this exists: host firewalls with default-deny inbound (UFW, strict
    /// firewalld, Windows public profile) drop all inbound QUIC while mDNS
    /// discovery still works, so peers look "paired but unreachable" and every
    /// send times out. QUIC streams are bidirectional, so a connection dialed
    /// from *either* side serves both directions — the dialer's outbound
    /// packets create conntrack state that the firewall honors for the return
    /// path. Combined with the periodic sweep in [`Self::start_background_tasks`],
    /// at least one side of every discovered pair keeps dialing out, and the
    /// other side reuses that connection via its alias instead of dialing
    /// into a firewall. No user firewall configuration needed.
    ///
    /// Security: trust gates stay fully in force. No `pending_handshakes`
    /// entry is created, so — unlike [`Self::send_handshake`], which is
    /// reserved for user-initiated pairing — this can never auto-trust anyone.
    /// Untrusted peers are dialed with `connect_allow_unknown` (which still
    /// rejects blocked certificates): that is what lets a *first* pairing
    /// succeed when the pairing side cannot be dialed inbound — the pairing
    /// side's own outbound warm dial reaches its peer, and its pairing
    /// handshake then rides back over that peer-initiated connection. The
    /// Hello grants the receiving peer nothing: it only records the reverse
    /// path, and its strict sends re-verify trust before ever reusing it.
    /// Blocked peers are never dialed. Dial failures are routine (peer online
    /// but firewalled, or offline) and logged at debug so the sweep doesn't
    /// spam the log.
    pub async fn ensure_peer_connection(&self, device_id: &str, ip: IpAddr, port: u16) {
        if port == 0 {
            return;
        }
        let addr = SocketAddr::new(ip, port);
        // Skip families our socket cannot speak (e.g. global IPv6 on an
        // IPv4-only socket). Discovery delivers the other family separately;
        // dialing anyway would just fail instantly on every sweep.
        if self.transport.is_unreachable_family(&addr) {
            debug!(
                "Skipping warm dial to {}: address family unreachable, waiting for alternate via discovery",
                addr
            );
            return;
        }
        // Fast path: a usable connection already exists (dialed or accepted).
        if self.transport.has_live_connection(&addr) {
            return;
        }
        if self.is_device_blocked(device_id) {
            return;
        }
        let trusted = self.is_device_trusted(device_id);
        // Trusted peers dial with strict certificate verification (an unknown
        // cert must fail: the trust set may have changed under us). Untrusted
        // peers dial tolerating an unknown cert — the connection is only a
        // transport for the pairing handshake, and message-level trust gates
        // remain in force regardless of what the peer claims.
        let dial = if trusted {
            self.transport.connect(addr).await
        } else {
            self.transport.connect_allow_unknown(addr).await
        };
        let conn = match dial {
            Ok(c) => c,
            Err(e) => {
                debug!("Peer warm dial to {} failed (will retry): {}", addr, e);
                return;
            }
        };
        // Re-check trust after the slow dial before sending anything, so a
        // peer blocked/unpaired mid-dial is not warmed any further.
        if trusted && !self.is_device_trusted(device_id) {
            debug!("Peer {} untrusted during warm dial; skipping Hello", addr);
            return;
        }
        if !trusted && self.is_device_blocked(device_id) {
            debug!("Peer {} blocked during warm dial; skipping Hello", addr);
            return;
        }
        if let Err(e) = self.send_hello(&conn).await {
            debug!("Hello to {} failed (will retry): {}", addr, e);
        }
    }

    /// Send a one-way [`Message::Hello`] over an already-established
    /// connection. Fire-and-forget: the receiver never acks, and we never
    /// wait — the next sweep/alias check converges if this one is lost.
    async fn send_hello(&self, conn: &quinn::Connection) -> Result<()> {
        let (mut send, _recv) = tokio::time::timeout(OPEN_STREAM_TIMEOUT, conn.open_bi())
            .await
            .map_err(|_| ConnectedError::Timeout("opening Hello stream timed out".to_string()))?
            .map_err(|e| {
                ConnectedError::Connection(format!("Failed to open Hello stream: {}", e))
            })?;
        send.write_all(&[QuicTransport::STREAM_TYPE_CONTROL])
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        let msg = Message::Hello {
            device_id: self.local_device.id.clone(),
            device_name: self.local_name.read().clone(),
            listening_port: self.local_device.port,
        };
        let data = crate::codec::encode_message(&msg, crate::PROTOCOL_VERSION)?;
        send.write_all(&(data.len() as u32).to_be_bytes())
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;
        debug!("Sent Hello to {}", conn.remote_address());
        Ok(())
    }

    /// Send a HandshakeAck to confirm trust after user approves a pairing request.
    /// This is used instead of send_handshake when responding to an incoming pairing request.
    /// This way, the initiator receives an Ack (not a new Handshake) and both sides are paired.
    pub async fn send_trust_confirmation(&self, target_ip: IpAddr, target_port: u16) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        let (mut send, _recv) = self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        let msg = Message::HandshakeAck {
            device_id: self.local_device.id.clone(),
            device_name: self.local_name.read().clone(),
            protocol_version: crate::PROTOCOL_VERSION,
        };

        let peer_version = self.peer_version_for_endpoint(addr.ip(), addr.port());
        let data = if peer_version <= 2 {
            crate::codec::encode_v1_handshake_ack(&self.local_device.id, &self.local_name.read())?
        } else {
            crate::codec::encode_message(&msg, peer_version)?
        };
        let len_bytes = (data.len() as u32).to_be_bytes();

        send.write_all(&len_bytes)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        info!("Sent trust confirmation to {}:{}", target_ip, target_port);
        Ok(())
    }

    /// Send unpair notification to a device
    pub async fn send_unpair_notification(
        &self,
        target_ip: IpAddr,
        target_port: u16,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        let (mut send, _recv) = match self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await
        {
            Ok(s) => s,
            Err(e) => {
                warn!("Could not send unpair notification: {}", e);
                return Ok(()); // Don't fail the unpair if we can't notify
            }
        };

        let msg = Message::DeviceUnpaired {
            device_id: self.local_device.id.clone(),
        };

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(addr.ip(), addr.port()),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        if send.write_all(&len_bytes).await.is_err() || send.write_all(&data).await.is_err() {
            warn!(
                "Failed to write unpair notification to {}:{}",
                target_ip, target_port
            );
        }
        let _ = send.finish();

        Ok(())
    }

    pub async fn send_clipboard(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        text: String,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        // Try to send, retry once if connection fails
        let result = self.send_clipboard_inner(addr, text.clone()).await;

        if let Err(ref e) = result {
            let should_retry = matches!(
                e,
                ConnectedError::Timeout(_) | ConnectedError::Connection(_) | ConnectedError::Io(_)
            );

            if should_retry {
                info!(
                    "Clipboard send to {} failed ({}), invalidating connection and retrying...",
                    addr, e
                );
                self.transport
                    .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);
                return self.send_clipboard_inner(addr, text).await;
            }
        }
        result
    }

    async fn send_clipboard_inner(&self, addr: SocketAddr, text: String) -> Result<()> {
        // No clipboard size limit — allow arbitrary payloads (user requested).
        // Establish the connection / open a stream FIRST so that we have a live
        // TLS session from which we can extract the peer's certificate fingerprint.
        // Previously, the trust check ran before `open_stream`, which meant that
        // after a restart (empty connection cache) the fingerprint was always None
        // and every operation failed with PeerNotTrusted.
        let (mut send, _recv) = self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        // M3: Verify the target is a trusted peer before sending sensitive clipboard data.
        // Now that the connection is established we can reliably read the fingerprint.
        let fingerprint = self.transport.get_connection_fingerprint(addr).await;
        match fingerprint {
            Some(ref fp) if self.key_store.read().is_trusted(fp) => {
                // Trusted — proceed
            }
            Some(ref fp) => {
                warn!(
                    "Refusing to send clipboard to untrusted peer {} (fingerprint: {})",
                    addr, fp
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
            None => {
                warn!(
                    "Refusing to send clipboard to {} — no TLS fingerprint available",
                    addr
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
        }

        let msg = Message::Clipboard { text };

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(addr.ip(), addr.port()),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        send.write_all(&len_bytes)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        Ok(())
    }

    /// Enable or disable accepting remote keyboard/pointer input on this
    /// device. This is the local safety gate; trust is checked separately.
    pub fn set_remote_input_enabled(&self, enabled: bool) {
        self.remote_input_enabled.store(enabled, Ordering::Relaxed);
        info!(
            "Remote input acceptance {}",
            if enabled { "enabled" } else { "disabled" }
        );
    }

    pub fn is_remote_input_enabled(&self) -> bool {
        self.remote_input_enabled.load(Ordering::Relaxed)
    }

    /// Start (or reuse) the sender-side input session for a peer. The session
    /// opens the input stream and performs the `Start`/`Started` handshake in
    /// the background, so this returns immediately.
    pub fn start_remote_input(&self, target_ip: IpAddr, target_port: u16) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);
        let mut sessions = self.remote_input_sessions.lock();
        if sessions.contains_key(&addr) {
            return Ok(());
        }
        let (tx, rx) = mpsc::channel(REMOTE_INPUT_CHANNEL_CAPACITY);
        let active = Arc::new(AtomicBool::new(false));
        let handle = spawn_remote_input_worker(
            self.transport.clone(),
            self.key_store.clone(),
            addr,
            rx,
            active.clone(),
        )?;
        let _ = tx.try_send(RemoteInputCommand::Start);
        sessions.insert(addr, RemoteInputSession { tx, handle, active });
        Ok(())
    }

    /// Whether a remote-input stream to this peer has completed its handshake
    /// and is currently open. Used by the phone UI to show approval status.
    pub fn is_remote_input_active(&self, target_ip: IpAddr, target_port: u16) -> bool {
        let addr = SocketAddr::new(target_ip, target_port);
        self.remote_input_sessions
            .lock()
            .get(&addr)
            .map(|session| session.active.load(Ordering::Acquire))
            .unwrap_or(false)
    }

    /// Queue an input batch for a peer. Creates the session lazily if needed.
    /// This is deliberately synchronous: callers (including UniFFI) must not
    /// reorder touch events by spawning one task per event.
    pub fn send_remote_input(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        events: Vec<RemoteInputEvent>,
    ) -> Result<()> {
        input::validate_events(&events).map_err(ConnectedError::Protocol)?;
        let addr = SocketAddr::new(target_ip, target_port);
        let mut sessions = self.remote_input_sessions.lock();

        if let Some(session) = sessions.get(&addr) {
            match session.tx.try_send(RemoteInputCommand::Events(events)) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Lossy under extreme backpressure; dropping a motion sample
                    // is preferable to unbounded memory growth.
                    debug!("Remote-input queue full for {}; dropping batch", addr);
                    return Ok(());
                }
                Err(mpsc::error::TrySendError::Closed(command)) => {
                    let RemoteInputCommand::Events(events) = command else {
                        return Ok(());
                    };
                    sessions.remove(&addr);
                    return self.queue_remote_input_locked(&mut sessions, addr, events);
                }
            }
        }

        self.queue_remote_input_locked(&mut sessions, addr, events)
    }

    fn queue_remote_input_locked(
        &self,
        sessions: &mut HashMap<SocketAddr, RemoteInputSession>,
        addr: SocketAddr,
        events: Vec<RemoteInputEvent>,
    ) -> Result<()> {
        let (tx, rx) = mpsc::channel(REMOTE_INPUT_CHANNEL_CAPACITY);
        let active = Arc::new(AtomicBool::new(false));
        let handle = spawn_remote_input_worker(
            self.transport.clone(),
            self.key_store.clone(),
            addr,
            rx,
            active.clone(),
        )?;
        match tx.try_send(RemoteInputCommand::Events(events)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => {
                debug!("Remote-input queue full for {}; dropping batch", addr);
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                return Err(ConnectedError::Connection(
                    "Remote-input worker stopped".to_string(),
                ));
            }
        }
        sessions.insert(addr, RemoteInputSession { tx, handle, active });
        Ok(())
    }

    /// Stop the sender-side session for a peer and close the input stream.
    pub fn stop_remote_input(&self, target_ip: IpAddr, target_port: u16) {
        let addr = SocketAddr::new(target_ip, target_port);
        if let Some(session) = self.remote_input_sessions.lock().remove(&addr) {
            let _ = session.tx.try_send(RemoteInputCommand::Stop);
            session.handle.abort();
        }
    }

    fn stop_all_remote_input(&self) {
        let sessions: Vec<RemoteInputSession> = self
            .remote_input_sessions
            .lock()
            .drain()
            .map(|(_, session)| session)
            .collect();
        for session in sessions {
            let _ = session.tx.try_send(RemoteInputCommand::Stop);
            session.handle.abort();
        }
    }

    pub async fn send_media_control(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        msg: crate::transport::MediaControlMessage,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        // Try to send, retry once if connection fails
        let result = self.send_media_control_inner(addr, msg.clone()).await;

        if let Err(ref e) = result {
            let should_retry = matches!(
                e,
                ConnectedError::Timeout(_) | ConnectedError::Connection(_) | ConnectedError::Io(_)
            );

            if should_retry {
                info!(
                    "Media control send to {} failed ({}), invalidating connection and retrying...",
                    addr, e
                );
                self.transport
                    .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);
                return self.send_media_control_inner(addr, msg).await;
            }
        }
        result
    }

    async fn send_media_control_inner(
        &self,
        addr: SocketAddr,
        msg: crate::transport::MediaControlMessage,
    ) -> Result<()> {
        // Establish the connection first so the TLS fingerprint is available.
        let (mut send, _recv) = self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        // M3: Verify the target is a trusted peer before sending media control data.
        let fingerprint = self.transport.get_connection_fingerprint(addr).await;
        match fingerprint {
            Some(ref fp) if self.key_store.read().is_trusted(fp) => {
                // Trusted — proceed
            }
            Some(ref fp) => {
                warn!(
                    "Refusing to send media control to untrusted peer {} (fingerprint: {})",
                    addr, fp
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
            None => {
                warn!(
                    "Refusing to send media control to {} — no TLS fingerprint available",
                    addr
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
        }

        let msg = Message::MediaControl(msg);

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(addr.ip(), addr.port()),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        send.write_all(&len_bytes)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        Ok(())
    }

    pub async fn send_remote_command(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        msg: crate::transport::RemoteCommandMessage,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        // Try to send, retry once if connection fails
        let result = self.send_remote_command_inner(addr, msg.clone()).await;

        if let Err(ref e) = result {
            let should_retry = matches!(
                e,
                ConnectedError::Timeout(_) | ConnectedError::Connection(_) | ConnectedError::Io(_)
            );

            if should_retry {
                info!(
                    "Remote command send to {} failed ({}), invalidating connection and retrying...",
                    addr, e
                );
                self.transport
                    .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);
                return self.send_remote_command_inner(addr, msg).await;
            }
        }
        result
    }

    async fn send_remote_command_inner(
        &self,
        addr: SocketAddr,
        msg: crate::transport::RemoteCommandMessage,
    ) -> Result<()> {
        // Establish the connection first so the TLS fingerprint is available.
        let (mut send, _recv) = self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        // Verify the target is a trusted peer before sending a remote command.
        let fingerprint = self.transport.get_connection_fingerprint(addr).await;
        match fingerprint {
            Some(ref fp) if self.key_store.read().is_trusted(fp) => {
                // Trusted — proceed
            }
            Some(ref fp) => {
                warn!(
                    "Refusing to send remote command to untrusted peer {} (fingerprint: {})",
                    addr, fp
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
            None => {
                warn!(
                    "Refusing to send remote command to {} — no TLS fingerprint available",
                    addr
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
        }

        let msg = Message::RemoteCommand(msg);

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(addr.ip(), addr.port()),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        send.write_all(&len_bytes)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.write_all(&data)
            .await
            .map_err(|e| ConnectedError::Io(e.into()))?;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        Ok(())
    }

    pub async fn send_telephony(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        msg: crate::telephony::TelephonyMessage,
    ) -> Result<()> {
        let addr = SocketAddr::new(target_ip, target_port);

        // Try to send, and if it fails due to connection issues, invalidate cache and retry once
        let result = self.send_telephony_inner(addr, &msg).await;

        if let Err(ref e) = result {
            // Check if this is a connection error that might be due to stale connection
            let should_retry = matches!(
                e,
                ConnectedError::Timeout(_) | ConnectedError::Connection(_) | ConnectedError::Io(_)
            );

            if should_retry {
                info!(
                    "Telephony send to {} failed ({}), invalidating connection and retrying...",
                    addr, e
                );
                self.transport
                    .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);

                // Retry once with fresh connection
                return self.send_telephony_inner(addr, &msg).await;
            }
        }

        result
    }

    async fn send_telephony_inner(
        &self,
        addr: SocketAddr,
        msg: &crate::telephony::TelephonyMessage,
    ) -> Result<()> {
        // Establish the connection first so the TLS fingerprint is available.
        let (mut send, _recv) = self
            .transport
            .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
            .await?;

        // M3: Verify the target is a trusted peer before sending sensitive telephony data.
        let fingerprint = self.transport.get_connection_fingerprint(addr).await;
        match fingerprint {
            Some(ref fp) if self.key_store.read().is_trusted(fp) => {
                // Trusted — proceed
            }
            Some(ref fp) => {
                warn!(
                    "Refusing to send telephony data to untrusted peer {} (fingerprint: {})",
                    addr, fp
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
            None => {
                warn!(
                    "Refusing to send telephony data to {} — no TLS fingerprint available",
                    addr
                );
                let _ = send.finish();
                return Err(ConnectedError::PeerNotTrusted);
            }
        }

        let msg = Message::Telephony(msg.clone());

        let data = crate::codec::encode_message(
            &msg,
            self.peer_version_for_endpoint(addr.ip(), addr.port()),
        )?;
        let len_bytes = (data.len() as u32).to_be_bytes();

        // Bound the writes: QUIC flow control means a peer that stops reading
        // would otherwise block this call forever once the window fills.
        tokio::time::timeout(CONTROL_SEND_TIMEOUT, async {
            send.write_all(&len_bytes)
                .await
                .map_err(|e| ConnectedError::Io(e.into()))?;
            send.write_all(&data)
                .await
                .map_err(|e| ConnectedError::Io(e.into()))
        })
        .await
        .map_err(|_| ConnectedError::Timeout("telephony send timed out".to_string()))??;
        send.finish().map_err(|e| ConnectedError::Io(e.into()))?;

        Ok(())
    }

    /// Fingerprint the device advertised at `(ip, port)` is expected to
    /// present, when its identity is already known locally.
    ///
    /// mDNS records are unauthenticated and addresses can be spoofed, recycled
    /// by DHCP or stale in the UI, so "dial whatever answers at this address"
    /// can deliver a file to the wrong endpoint. When this returns `Some`,
    /// [`Self::dial_for_file_send`] requires the connection to present exactly
    /// this fingerprint. `None` means the endpoint maps to no known device —
    /// allowed only for explicit first-contact sends, where the receiver
    /// prompts before accepting.
    ///
    /// Prefers a trusted record over an unpaired one when both exist for the
    /// same device id. Fail-closed: a mismatch (or ambiguity) never falls back
    /// to an unauthenticated send.
    fn expected_fingerprint_for_endpoint(&self, ip: IpAddr, port: u16) -> Option<String> {
        let device_id = self.discovery.get_device_id_for_endpoint(ip, port)?;
        let key_store = self.key_store.read();
        let mut unpaired = None;
        for peer in key_store.get_all_known_peers() {
            if peer.device_id.as_deref() != Some(device_id.as_str()) {
                continue;
            }
            match peer.status {
                PeerStatus::Trusted => return Some(peer.fingerprint),
                PeerStatus::Unpaired if unpaired.is_none() => unpaired = Some(peer.fingerprint),
                _ => {}
            }
        }
        unpaired
    }

    /// True when the cached connection for `addr` presents exactly
    /// `expected` as its TLS fingerprint.
    async fn connection_matches_identity(&self, addr: SocketAddr, expected: &str) -> bool {
        self.transport
            .get_connection_fingerprint(addr)
            .await
            .is_some_and(|actual| actual == expected)
    }

    /// Dial `addr` for an outgoing file stream, binding the connection to a
    /// known identity when one is expected.
    ///
    /// * `Some(expected)` — strict dial (the verifier accepts only known
    ///   peers) plus an exact fingerprint check, checked again after one
    ///   fresh redial so a stale cache alias to another device cannot fail a
    ///   legitimate send. A mismatch closes the connection and fails closed.
    /// * `None` — the endpoint maps to no known device: use the
    ///   allow-unknown dial for first-contact sends; the receiver prompts
    ///   before accepting.
    async fn dial_for_file_send(
        &self,
        addr: SocketAddr,
        expected_fingerprint: Option<&str>,
    ) -> Result<quinn::Connection> {
        let Some(expected) = expected_fingerprint else {
            return self.transport.connect_allow_unknown(addr).await;
        };

        // Strict dial: an unknown certificate already fails inside the
        // verifier. The explicit fingerprint check then rejects a *different
        // known* device answering at this address.
        let mut connection = self.transport.connect(addr).await?;
        if self.connection_matches_identity(addr, expected).await {
            return Ok(connection);
        }

        // Stale cache/alias remnants can point at another (still trusted)
        // device. Drop the entry and dial fresh once before failing closed.
        debug!(
            "Cached connection to {} does not match expected identity; redialing fresh",
            addr
        );
        self.transport
            .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_STALE);
        connection = self.transport.connect(addr).await?;

        if self.connection_matches_identity(addr, expected).await {
            Ok(connection)
        } else {
            warn!(
                "Refusing file send to {}: endpoint does not present the expected identity {}",
                addr, expected
            );
            self.transport
                .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_REJECTED);
            Err(ConnectedError::IdentityMismatch)
        }
    }

    pub async fn send_file(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        file_path: PathBuf,
    ) -> Result<String> {
        let expected_fingerprint = self.expected_fingerprint_for_endpoint(target_ip, target_port);
        let peer_name = target_ip.to_string();
        self.send_file_prepared(
            target_ip,
            target_port,
            file_path,
            expected_fingerprint,
            peer_name,
        )
        .await
    }

    /// Send a file or directory to a device that must already be trusted,
    /// pinning the connection to that device's stored TLS fingerprint.
    ///
    /// Unlike [`Self::send_file`], this does not rely on mDNS/discovery to
    /// bind the endpoint to an identity. It is intended for callers such as the
    /// headless daemon that already resolved a trusted device and endpoint.
    /// Fails closed if the device is not trusted or its identity is ambiguous.
    pub async fn send_file_to_trusted_device(
        &self,
        device_id: &str,
        target_ip: IpAddr,
        target_port: u16,
        file_path: PathBuf,
    ) -> Result<String> {
        if target_port == 0 {
            return Err(ConnectedError::InvalidAddress(
                "Target port must not be zero".to_string(),
            ));
        }

        let matches: Vec<_> = self
            .key_store
            .read()
            .get_trusted_peers()
            .into_iter()
            .filter(|peer| {
                peer.status == PeerStatus::Trusted && peer.device_id.as_deref() == Some(device_id)
            })
            .collect();

        let peer = match matches.len() {
            0 => return Err(ConnectedError::PeerNotTrusted),
            1 => matches.into_iter().next().expect("checked length"),
            _ => {
                return Err(ConnectedError::PairingFailed(format!(
                    "Multiple trusted identities claim device '{device_id}'"
                )));
            }
        };

        let peer_name = peer.name.unwrap_or_else(|| device_id.to_string());
        self.send_file_prepared(
            target_ip,
            target_port,
            file_path,
            Some(peer.fingerprint),
            peer_name,
        )
        .await
    }

    async fn send_file_prepared(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        file_path: PathBuf,
        expected_fingerprint: Option<String>,
        peer_name: String,
    ) -> Result<String> {
        if !file_path.exists() {
            return Err(ConnectedError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "File not found",
            )));
        }

        let addr = SocketAddr::new(target_ip, target_port);
        // Bind the stream to the device the user selected: when this endpoint
        // maps to a known device, the connection must present exactly that
        // device's certificate. Only genuinely unknown endpoints (explicit
        // first-contact sends, receiver-prompted) use the allow-unknown dial.
        let connection = self
            .dial_for_file_send(addr, expected_fingerprint.as_deref())
            .await?;

        let event_tx = self.event_tx.clone();
        let transfer_id = uuid::Uuid::new_v4().to_string();

        // Create cancel flag for this transfer
        let cancel_flag = Arc::new(AtomicBool::new(false));

        self.active_outgoing_transfers
            .write()
            .insert(transfer_id.clone(), cancel_flag.clone());

        let active_transfers = self.active_outgoing_transfers.clone();
        let tid_for_cleanup = transfer_id.clone();
        let peer_version = self
            .discovery
            .get_version_for_endpoint(target_ip, target_port);

        tokio::spawn(async move {
            let (progress_tx, progress_rx) = mpsc::unbounded_channel();
            let mut progress_rx = progress_rx;

            // Bridge internal progress to public event bus
            let tid = tid_for_cleanup.clone();
            let p_peer = peer_name.clone();
            let p_tx = event_tx.clone();

            tokio::spawn(async move {
                while let Some(progress) = progress_rx.recv().await {
                    let event = match progress {
                        TransferProgress::Pending { .. } => {
                            // Pending is only used for incoming transfers, skip for outgoing
                            continue;
                        }
                        TransferProgress::Starting {
                            filename,
                            total_size,
                        } => ConnectedEvent::TransferStarting {
                            id: tid.clone(),
                            filename,
                            total_size,
                            peer_device: p_peer.clone(),
                            direction: TransferDirection::Outgoing,
                        },
                        TransferProgress::Progress {
                            bytes_transferred,
                            total_size,
                        } => ConnectedEvent::TransferProgress {
                            id: tid.clone(),
                            bytes_transferred,
                            total_size,
                        },
                        TransferProgress::Completed { filename, .. } => {
                            ConnectedEvent::TransferCompleted {
                                id: tid.clone(),
                                filename,
                            }
                        }
                        TransferProgress::Failed { error } => ConnectedEvent::TransferFailed {
                            id: tid.clone(),
                            error,
                        },
                        TransferProgress::Cancelled => ConnectedEvent::TransferFailed {
                            id: tid.clone(),
                            error: "Cancelled".into(),
                        },
                    };
                    let _ = p_tx.send(event);
                }
            });

            let file_transfer = FileTransfer::new(connection, peer_version);
            let result = file_transfer
                .send_file(&file_path, Some(progress_tx), Some(cancel_flag))
                .await;

            // Clean up the transfer from active transfers
            active_transfers.write().remove(&tid_for_cleanup);

            if let Err(e) = result {
                let is_cancelled = matches!(
                    &e,
                    ConnectedError::TransferFailed(msg)
                        if msg.eq_ignore_ascii_case("cancelled")
                            || msg.eq_ignore_ascii_case("cancelled by receiver")
                );

                // Cancellation already emits a progress-derived Cancelled event.
                // Avoid sending an extra TransferFailed("File transfer failed: Cancelled")
                // that confuses the UI and shows a false error toast.
                if is_cancelled {
                    return;
                }

                let _ = event_tx.send(ConnectedEvent::TransferFailed {
                    id: tid_for_cleanup,
                    error: e.to_string(),
                });
            }
        });

        Ok(transfer_id)
    }

    /// Send a batch of files sequentially over a single stream
    pub async fn send_files(
        &self,
        target_ip: IpAddr,
        target_port: u16,
        file_paths: Vec<PathBuf>,
    ) -> Result<String> {
        if file_paths.is_empty() {
            return Err(ConnectedError::InitializationError(
                "No files specified for batch transfer".to_string(),
            ));
        }

        for path in &file_paths {
            if !path.exists() {
                return Err(ConnectedError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("File not found: {:?}", path),
                )));
            }
        }

        let addr = SocketAddr::new(target_ip, target_port);
        // Bind the batch stream to the device the user selected — see
        // `send_file` for the identity rules.
        let expected_fingerprint = self.expected_fingerprint_for_endpoint(target_ip, target_port);
        let connection = self
            .dial_for_file_send(addr, expected_fingerprint.as_deref())
            .await?;

        let event_tx = self.event_tx.clone();
        let transfer_id = uuid::Uuid::new_v4().to_string();
        let peer_name = target_ip.to_string();

        // Create cancel flag for this transfer
        let cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_outgoing_transfers
            .write()
            .insert(transfer_id.clone(), cancel_flag.clone());

        let active_transfers = self.active_outgoing_transfers.clone();
        let tid_for_cleanup = transfer_id.clone();
        let peer_version = self
            .discovery
            .get_version_for_endpoint(target_ip, target_port);

        tokio::spawn(async move {
            let (progress_tx, progress_rx) = mpsc::unbounded_channel();
            let mut progress_rx = progress_rx;

            // Bridge internal progress to public event bus
            let tid = tid_for_cleanup.clone();
            let p_peer = peer_name.clone();
            let p_tx = event_tx.clone();

            tokio::spawn(async move {
                while let Some(progress) = progress_rx.recv().await {
                    let event = match progress {
                        TransferProgress::Pending { .. } => {
                            continue;
                        }
                        TransferProgress::Starting {
                            filename,
                            total_size,
                        } => ConnectedEvent::TransferStarting {
                            id: tid.clone(),
                            filename,
                            total_size,
                            peer_device: p_peer.clone(),
                            direction: TransferDirection::Outgoing,
                        },
                        TransferProgress::Progress {
                            bytes_transferred,
                            total_size,
                        } => ConnectedEvent::TransferProgress {
                            id: tid.clone(),
                            bytes_transferred,
                            total_size,
                        },
                        TransferProgress::Completed { filename, .. } => {
                            ConnectedEvent::TransferCompleted {
                                id: tid.clone(),
                                filename,
                            }
                        }
                        TransferProgress::Failed { error } => ConnectedEvent::TransferFailed {
                            id: tid.clone(),
                            error,
                        },
                        TransferProgress::Cancelled => ConnectedEvent::TransferFailed {
                            id: tid.clone(),
                            error: "Cancelled".into(),
                        },
                    };
                    let _ = p_tx.send(event);
                }
            });

            let file_transfer = FileTransfer::new(connection, peer_version);
            let result = file_transfer
                .send_batch(
                    "Batch Transfer",
                    &file_paths,
                    Some(progress_tx),
                    Some(cancel_flag),
                )
                .await;

            // Clean up the transfer from active transfers
            active_transfers.write().remove(&tid_for_cleanup);

            if let Err(e) = result {
                let is_cancelled = matches!(
                    &e,
                    ConnectedError::TransferFailed(msg)
                        if msg.eq_ignore_ascii_case("cancelled")
                            || msg.eq_ignore_ascii_case("cancelled by receiver")
                );

                if is_cancelled {
                    return;
                }

                let _ = event_tx.send(ConnectedEvent::TransferFailed {
                    id: tid_for_cleanup,
                    error: e.to_string(),
                });
            }
        });

        Ok(transfer_id)
    }

    /// Cancel an active outgoing file transfer by its transfer_id.
    /// This sets the cancellation flag, which will be checked by the transfer task,
    /// causing it to stop.
    pub fn cancel_file_transfer(&self, transfer_id: &str) -> Result<()> {
        let mut transfers = self.active_outgoing_transfers.write();
        if let Some(cancel_flag) = transfers.remove(transfer_id) {
            // Set the cancellation flag (ignore error if already dropped)
            cancel_flag.store(true, Ordering::Relaxed);
            info!("Cancelled file transfer: {}", transfer_id);
            Ok(())
        } else {
            Err(ConnectedError::InitializationError(format!(
                "No active file transfer with id: {}",
                transfer_id
            )))
        }
    }

    /// Cancel all active file transfers (both outgoing and incoming).
    /// Used during graceful shutdown to ensure peers receive Cancel messages.
    pub fn cancel_all_file_transfers(&self) {
        let outgoing_ids: Vec<String> = self
            .active_outgoing_transfers
            .write()
            .keys()
            .cloned()
            .collect();
        for id in &outgoing_ids {
            let _ = self.cancel_file_transfer(id);
        }

        let incoming_ids: Vec<String> = self
            .active_incoming_transfers
            .write()
            .keys()
            .cloned()
            .collect();
        for id in &incoming_ids {
            let _ = self.cancel_incoming_file_transfer(id);
        }
    }

    /// Cancel an active incoming file transfer by its transfer_id.
    /// This sets the cancellation flag, which will send a Cancel message to the sender
    /// and clean up the partial file.
    pub fn cancel_incoming_file_transfer(&self, transfer_id: &str) -> Result<()> {
        let mut transfers = self.active_incoming_transfers.write();
        if let Some(cancel_flag) = transfers.remove(transfer_id) {
            // Set the cancellation flag (ignore error if already dropped)
            cancel_flag.store(true, Ordering::Relaxed);
            info!("Cancelled incoming file transfer: {}", transfer_id);
            Ok(())
        } else {
            Err(ConnectedError::InitializationError(format!(
                "No active incoming file transfer with id: {}",
                transfer_id
            )))
        }
    }

    fn invalidate_connection_by_device_id(&self, device_id: &str, reason: &[u8]) {
        let discovered = self.discovery.get_discovered_devices();
        info!(
            "Looking for device {} in {} discovered devices",
            device_id,
            discovered.len()
        );
        for d in &discovered {
            info!("  - discovered device: id={}, ip={}", d.id, d.ip);
        }

        if let Some(device) = discovered.iter().find(|d| d.id == device_id) {
            if let Some(ip) = device.ip_addr() {
                let addr = SocketAddr::new(ip, device.port);
                self.transport.invalidate_connection(&addr, reason);
                info!(
                    "Invalidated connection cache for device {} at {}",
                    device_id, addr
                );
            } else {
                warn!(
                    "Could not parse IP address '{}' for device {}",
                    device.ip, device_id
                );
            }
        } else {
            warn!(
                "Device {} not found in discovered devices, cannot invalidate connection",
                device_id
            );
        }
    }

    /// Check if an IP has a pending outgoing handshake (matches any port on that IP)
    pub fn has_pending_handshake(&self, ip: &IpAddr) -> bool {
        self.pending_handshakes
            .read()
            .keys()
            .any(|addr| &addr.ip() == ip)
    }

    /// Check if a SocketAddr has a pending handshake
    pub fn has_pending_handshake_addr(&self, addr: &SocketAddr) -> bool {
        self.pending_handshakes.read().contains_key(addr)
    }

    /// Unpair a device - removes trust but keeps record to prevent auto-re-pairing.
    /// The device will need to go through pairing request flow again.
    pub async fn unpair_device(&self, fingerprint: &str) -> Result<()> {
        let (device_id, device_name, target) = {
            let ks = self.key_store.read();
            let info = ks.get_peer_info(fingerprint);
            if let Some(p) = info {
                let did = p.device_id.unwrap_or_else(|| "unknown".to_string());
                let name = p.name.unwrap_or_else(|| "Unknown".to_string());

                // Try to find IP/Port
                let target = self
                    .discovery
                    .get_device_by_id(&did)
                    .and_then(|d| d.ip_addr().map(|ip| (ip, d.port)));

                (did, name, target)
            } else {
                ("unknown".to_string(), "Unknown".to_string(), None)
            }
        };

        if let Some((ip, port)) = target {
            self.pending_handshakes
                .write()
                .remove(&SocketAddr::new(ip, port));
        }

        // Try to notify peer while it is still trusted locally, so opening the
        // control stream is permitted even when pairing mode is disabled.
        if let Some((ip, port)) = target {
            let _ = self.send_unpair_notification(ip, port).await;
        }

        // Mark as unpaired in keystore (keeps record to prevent auto-re-pairing)
        self.key_store
            .write()
            .unpair_peer(fingerprint.to_string())?;

        // Clear notified state so we'll send the notification on next discovery
        self.notified_unpairs.write().remove(&device_id);

        // Invalidate cached connection
        self.invalidate_connection_by_device_id(&device_id, QuicTransport::CLOSE_REASON_UNPAIRED);
        self.transport.invalidate_connection_by_fingerprint(
            fingerprint,
            QuicTransport::CLOSE_REASON_UNPAIRED,
        );

        // Emit DeviceUnpaired event
        let _ = self.event_tx.send(ConnectedEvent::DeviceUnpaired {
            device_id: device_id.clone(),
            device_name,
        });

        info!(
            "Unpaired device {} - trust removed, requires re-pairing",
            device_id
        );
        Ok(())
    }

    /// Unpair a device by its device_id - removes trust but keeps record.
    pub async fn unpair_device_by_id(&self, device_id: &str) -> Result<()> {
        let (fingerprint, device_name, target) = {
            let ks = self.key_store.read();
            let peers = ks.get_all_known_peers();
            if let Some(p) = peers
                .into_iter()
                .find(|p| p.device_id.as_deref() == Some(device_id))
            {
                let name = p.name.unwrap_or_else(|| "Unknown".to_string());

                // Try to find IP/Port
                let target = self
                    .discovery
                    .get_device_by_id(device_id)
                    .and_then(|d| d.ip_addr().map(|ip| (ip, d.port)));

                (Some(p.fingerprint), name, target)
            } else {
                (None, "Unknown".to_string(), None)
            }
        };

        if let Some(fp) = fingerprint {
            if let Some((ip, port)) = target {
                self.pending_handshakes
                    .write()
                    .remove(&SocketAddr::new(ip, port));
            }

            // Try to notify peer while it is still trusted locally, so opening
            // the control stream is permitted even when pairing mode is disabled.
            if let Some((ip, port)) = target {
                let _ = self.send_unpair_notification(ip, port).await;
            }

            // Mark as unpaired in keystore (keeps record to prevent auto-re-pairing)
            self.key_store.write().unpair_peer(fp.clone())?;

            // Clear notified state so we'll send the notification on next discovery
            self.notified_unpairs.write().remove(device_id);

            self.transport
                .invalidate_connection_by_fingerprint(&fp, QuicTransport::CLOSE_REASON_UNPAIRED);
        }

        // Invalidate any cached connection to this device
        self.invalidate_connection_by_device_id(device_id, QuicTransport::CLOSE_REASON_UNPAIRED);

        // Emit event so UI updates
        let _ = self.event_tx.send(ConnectedEvent::DeviceUnpaired {
            device_id: device_id.to_string(),
            device_name,
        });

        info!(
            "Unpaired device {} - trust removed, requires re-pairing",
            device_id
        );
        Ok(())
    }

    async fn start_background_tasks(self: &Arc<Self>) -> Result<()> {
        // 0. Periodic connection cache cleanup
        let transport_cleanup = self.transport.clone();
        let h = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                interval.tick().await;
                transport_cleanup.cleanup_stale_connections();
            }
        });
        self.background_tasks.write().push(h);

        // 0b. Periodic cleanup of stale pending handshakes (remove entries older than 5 minutes)
        let pending_handshakes_cleanup = self.pending_handshakes.clone();
        let h = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                let cutoff = Instant::now().checked_sub(Duration::from_secs(300));
                let mut hs = pending_handshakes_cleanup.write();
                let before = hs.len();
                hs.retain(|_, pending| cutoff.is_none_or(|c| pending.started_at > c));
                let removed = before - hs.len();
                if removed > 0 {
                    debug!("Cleaned up {} stale pending handshakes", removed);
                }
            }
        });
        self.background_tasks.write().push(h);

        // 0c. Peer connection warmer. Keeps a live QUIC path to every
        // discovered peer — trusted or not — so sends reuse connections
        // instead of dialing into host firewalls, and a first pairing
        // initiated from either side can ride a reverse path (see
        // ensure_peer_connection docs). Skipped peers cost one cache read;
        // dead peers cost one background dial per interval.
        {
            let this = Arc::clone(self);
            let h = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(PEER_WARM_STARTUP_DELAY_SECS)).await;
                let mut interval =
                    tokio::time::interval(Duration::from_secs(PEER_WARM_INTERVAL_SECS));
                loop {
                    interval.tick().await;
                    for d in this.get_discovered_devices() {
                        if let Some(ip) = d.ip_addr() {
                            let peer = this.clone();
                            let (id, port) = (d.id.clone(), d.port);
                            tokio::spawn(async move {
                                peer.ensure_peer_connection(&id, ip, port).await;
                            });
                        }
                    }
                }
            });
            self.background_tasks.write().push(h);
        }

        // 1. Discovery Listener
        let (disco_tx, mut disco_rx) = mpsc::unbounded_channel();
        let discovery_started = match self.discovery.start_listening(disco_tx) {
            Ok(()) => true,
            Err(e) => {
                #[cfg(any(target_os = "android", target_os = "ios"))]
                {
                    warn!(
                        "mDNS browse unavailable on {}; continuing without multicast discovery: {}",
                        std::env::consts::OS,
                        e
                    );
                    false
                }
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                {
                    return Err(ConnectedError::Discovery(e.to_string()));
                }
            }
        };

        if discovery_started {
            let event_tx = self.event_tx.clone();
            let key_store_clone = self.key_store.clone();
            let transport_clone = self.transport.clone();
            let notified_unpairs_clone = self.notified_unpairs.clone();
            let local_device_id = self.local_device.id.clone();
            let warmer = Arc::clone(self);
            let h = tokio::spawn(async move {
                while let Some(event) = disco_rx.recv().await {
                    match event {
                        DiscoveryEvent::DeviceFound(d) => {
                            // When a device is discovered, check if we have it marked as
                            // unpaired in our keystore. If so, send an unpair notification
                            // so the remote peer learns it has been unpaired.
                            let device_id = d.id.clone();
                            if let Some(ip) = d.ip_addr() {
                                let should_notify = {
                                    let ks = key_store_clone.read();
                                    let notified = notified_unpairs_clone.read();
                                    let is_unpaired = ks.get_all_known_peers().iter().any(|p| {
                                        p.device_id.as_deref() == Some(&device_id)
                                            && p.status == PeerStatus::Unpaired
                                    });
                                    is_unpaired && !notified.contains(&device_id)
                                };

                                if should_notify {
                                    info!(
                                        "Discovered unpaired device {}, sending unpair notification",
                                        device_id
                                    );
                                    let addr = SocketAddr::new(ip, d.port);
                                    if let Ok((mut send, _recv)) = transport_clone
                                        .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
                                        .await
                                    {
                                        let msg = Message::DeviceUnpaired {
                                            device_id: local_device_id.clone(),
                                        };
                                        if let Ok(data) =
                                            crate::codec::encode_message(&msg, d.protocol_version)
                                        {
                                            let len_bytes = (data.len() as u32).to_be_bytes();
                                            let _ = send.write_all(&len_bytes).await;
                                            let _ = send.write_all(&data).await;
                                            let _ = send.finish();
                                            // Mark as notified so we don't spam
                                            notified_unpairs_clone.write().insert(device_id);
                                        }
                                    }
                                }
                            }

                            // Peer warmer: a newly discovered peer gets an
                            // immediate dial+Hello instead of waiting for the
                            // periodic sweep, so the first user action reuses a
                            // live connection. Untrusted peers are warmed too
                            // (with `connect_allow_unknown`): falling back to
                            // user-initiated pairing hides "who can dial whom"
                            // from firewalls, and a peer that cannot be dialed
                            // inbound can still pair over the reverse path.
                            // Concurrent dials to the same address are coalesced
                            // by the transport's connecting guard; redundant
                            // ensures are a cache read (see
                            // ensure_peer_connection).
                            if let Some(ip) = d.ip_addr() {
                                let peer = warmer.clone();
                                let (id, port) = (d.id.clone(), d.port);
                                tokio::spawn(async move {
                                    peer.ensure_peer_connection(&id, ip, port).await;
                                });
                            }

                            let _ = event_tx.send(ConnectedEvent::DeviceFound(d));
                        }
                        DiscoveryEvent::DeviceLost(id) => {
                            let _ = event_tx.send(ConnectedEvent::DeviceLost(id));
                        }
                        DiscoveryEvent::Error(msg) => {
                            let _ = event_tx
                                .send(ConnectedEvent::Error(format!("Discovery error: {}", msg)));
                        }
                    }
                }
            });
            self.background_tasks.write().push(h);
        }

        // 2. Transport Listener (Incoming Messages)
        // Bound transport ingress so an untrusted LAN peer cannot enqueue an
        // unlimited number of streams or control messages while handlers are
        // busy. Backpressure reaches the QUIC accept loop when these fill.
        let (msg_tx, mut msg_rx) = mpsc::channel(128);
        let (file_tx, mut file_rx) = mpsc::channel(32);
        let (fs_tx, mut fs_rx) = mpsc::channel(32);
        let (input_tx, mut input_rx) = mpsc::channel(16);
        let (node_tx, mut node_rx) = mpsc::channel(16);

        self.transport
            .start_server(msg_tx, file_tx, fs_tx, input_tx, node_tx)
            .await?;

        // Handle authenticated Node/Server RPC streams.
        let node_provider = self.server_rpc_provider.clone();
        let node_key_store = self.key_store.clone();
        let h = tokio::spawn(async move {
            while let Some((fingerprint, mut send, mut recv)) = node_rx.recv().await {
                let provider = node_provider.clone();
                let key_store = node_key_store.clone();
                tokio::spawn(async move {
                    let trusted = key_store.read().is_trusted(&fingerprint);
                    let response = if !trusted {
                        crate::server::ServerResponse::error("peer is not trusted")
                    } else {
                        match tokio::time::timeout(
                            Duration::from_secs(10),
                            crate::server::read_server_request(&mut recv),
                        )
                        .await
                        {
                            Ok(Ok(request))
                                if request.version == crate::server::SERVER_RPC_VERSION =>
                            {
                                let handler = provider.read().clone();
                                match handler {
                                    Some(handler) => {
                                        let peer = fingerprint.clone();
                                        tokio::task::spawn_blocking(move || {
                                            handler.handle_server_request(&peer, request.request)
                                        })
                                        .await
                                        .unwrap_or_else(
                                            |_| {
                                                crate::server::ServerResponse::error(
                                                    "server handler failed",
                                                )
                                            },
                                        )
                                    }
                                    None => crate::server::ServerResponse::error(
                                        "peer does not implement server RPC",
                                    ),
                                }
                            }
                            Ok(Ok(_)) => crate::server::ServerResponse::error(
                                "unsupported server RPC version",
                            ),
                            _ => crate::server::ServerResponse::error("invalid server RPC request"),
                        }
                    };
                    let _ = tokio::time::timeout(
                        Duration::from_secs(10),
                        crate::server::write_server_response(&mut send, &response),
                    )
                    .await;
                    let _ = send.finish();
                });
            }
        });
        self.background_tasks.write().push(h);

        let event_tx = self.event_tx.clone();
        let key_store_control = self.key_store.clone();
        let local_id = self.local_device.id.clone();
        let local_name = self.local_name.clone();
        let pending_handshakes = self.pending_handshakes.clone();
        let pending_pairing_requests = self.pending_pairing_requests.clone();
        let discovery = self.discovery.clone();
        let transport = self.transport.clone();
        let notified_unpairs = self.notified_unpairs.clone();

        // Handle Control Messages
        let h = tokio::spawn(async move {
            let key_store = key_store_control;
            while let Some((addr, fingerprint, msg, send_stream)) = msg_rx.recv().await {
                match msg {
                    Message::Handshake {
                        device_id,
                        device_name,
                        listening_port,
                        protocol_version,
                    } => {
                        let mut send_stream = send_stream;
                        let resolved_type = discovery
                            .get_device_by_id(&device_id)
                            .map(|d| d.device_type)
                            .unwrap_or(DeviceType::Unknown);

                        let device = Device::new_with_version(
                            device_id.clone(),
                            device_name.clone(),
                            addr.ip(),
                            listening_port,
                            resolved_type,
                            protocol_version,
                        );

                        if let Some(event) = upsert_connected_device_guarded(
                            &discovery,
                            &key_store,
                            device.clone(),
                            &fingerprint,
                        ) {
                            match event {
                                DiscoveryEvent::DeviceFound(d) => {
                                    let _ = event_tx.send(ConnectedEvent::DeviceFound(d));
                                }
                                DiscoveryEvent::DeviceLost(id) => {
                                    let _ = event_tx.send(ConnectedEvent::DeviceLost(id));
                                }
                                DiscoveryEvent::Error(msg) => {
                                    let _ = event_tx.send(ConnectedEvent::Error(format!(
                                        "Discovery error: {}",
                                        msg
                                    )));
                                }
                            }
                        }

                        // Register alias for the active connection if port differs
                        if listening_port != 0 && listening_port != addr.port() {
                            let listening_addr = SocketAddr::new(addr.ip(), listening_port);
                            transport.register_connection_alias(addr, listening_addr);
                        }

                        // Take a single KeyStore snapshot to avoid inconsistent state
                        // between multiple separate reads (TOCTOU within the lock).
                        let (is_trusted, is_unpaired, _needs_pairing) = {
                            let ks = key_store.read();
                            (
                                ks.is_trusted(&fingerprint),
                                ks.is_unpaired(&fingerprint),
                                ks.needs_pairing_request(&fingerprint),
                            )
                        };
                        // Retrieve pending entry matching this IP (outbound handshake was keyed by
                        // SocketAddr with the peer's listening port; incoming addr uses ephemeral port
                        // so we match by IP).
                        let pending_entry = {
                            let hs = pending_handshakes.read();
                            hs.iter()
                                .find(|(k, _)| k.ip() == addr.ip())
                                .map(|(_, v)| v.clone())
                        };
                        let has_pending = pending_entry.is_some();

                        // If WE initiated the pairing (pending outbound handshake),
                        // auto-trust the handshake regardless of unpaired status.
                        // The is_unpaired guard only applies to INCOMING connections
                        // where we did NOT initiate the pairing.
                        if !is_trusted && has_pending {
                            // Security: fail closed. If we don't know which
                            // fingerprint this pending handshake expected, we
                            // must NOT auto-trust — otherwise any peer from
                            // the same IP could get itself trusted.
                            let pending_fp_matches = match &pending_entry {
                                Some(pending) => pending
                                    .fingerprint
                                    .as_ref()
                                    .is_some_and(|expected_fp| *expected_fp == fingerprint),
                                None => false,
                            };

                            if pending_fp_matches {
                                info!(
                                    "Auto-trusting peer from Handshake (pending outbound pairing): {} - {}",
                                    device_name, fingerprint
                                );

                                // Write trust *before* removing the pending
                                // entry: the foreground pairing waiter treats
                                // "pending entry gone" as a resolution signal
                                // and re-checks trust, so the trust change must
                                // already be visible when the entry vanishes.
                                if let Err(e) = key_store.write().trust_peer(
                                    fingerprint.clone(),
                                    Some(device_id.clone()),
                                    Some(device_name.clone()),
                                ) {
                                    error!("Failed to auto-trust peer: {}", e);
                                }

                                pending_handshakes
                                    .write()
                                    .retain(|k, _| k.ip() != addr.ip());

                                // Emit DeviceFound to refresh UI
                                let known_device = discovery.get_device_by_id(&device_id);
                                let resolved_type = known_device
                                    .as_ref()
                                    .map(|dev| dev.device_type)
                                    .unwrap_or(DeviceType::Unknown);
                                let resolved_port = known_device
                                    .as_ref()
                                    .map(|dev| dev.port)
                                    .filter(|port| *port != 0)
                                    .unwrap_or_else(|| {
                                        if listening_port != 0 {
                                            listening_port
                                        } else {
                                            addr.port()
                                        }
                                    });
                                let d = Device::new_with_version(
                                    device_id,
                                    device_name.clone(),
                                    addr.ip(),
                                    resolved_port,
                                    resolved_type,
                                    protocol_version,
                                );
                                let _ = upsert_connected_device_guarded(
                                    &discovery,
                                    &key_store,
                                    d.clone(),
                                    &fingerprint,
                                );
                                let _ = event_tx.send(ConnectedEvent::DeviceFound(d));

                                if let Some(mut send) = send_stream.take() {
                                    let msg = Message::HandshakeAck {
                                        device_id: local_id.clone(),
                                        device_name: local_name.read().clone(),
                                        protocol_version: crate::PROTOCOL_VERSION,
                                    };
                                    if let Ok(data) = if protocol_version <= 2 {
                                        crate::codec::encode_v1_handshake_ack(
                                            &local_id,
                                            &local_name.read(),
                                        )
                                    } else {
                                        crate::codec::encode_message(&msg, protocol_version)
                                    } {
                                        let len_bytes = (data.len() as u32).to_be_bytes();
                                        if send.write_all(&len_bytes).await.is_ok() {
                                            let _ = send.write_all(&data).await;
                                        }
                                        let _ = send.finish();
                                    }
                                }

                                continue;
                            }
                        }

                        // If unpaired, require re-approval (incoming connection, not our pending handshake)
                        if is_unpaired {
                            info!(
                                "Received Handshake from UNPAIRED peer (requires re-approval): {} - {}",
                                device_name, fingerprint
                            );
                            record_pending_pairing_request(
                                &pending_pairing_requests,
                                device_id.clone(),
                                fingerprint.clone(),
                                addr,
                                listening_port,
                            );
                            let _ = event_tx.send(ConnectedEvent::PairingRequest {
                                fingerprint: fingerprint.clone(),
                                device_name,
                                device_id,
                            });
                            continue;
                        }

                        if !is_trusted {
                            // NEVER auto-trust incoming Handshakes - always require user approval
                            // This is a security measure: just because we're in pairing mode
                            // doesn't mean we should auto-trust anyone who connects to us.
                            // Pairing mode only affects OUR outgoing handshakes being auto-trusted
                            // by the remote side when we receive their HandshakeAck.
                            info!(
                                "Received Handshake from untrusted peer: {} - {} (showing pairing request)",
                                device_name, fingerprint
                            );
                            record_pending_pairing_request(
                                &pending_pairing_requests,
                                device_id.clone(),
                                fingerprint.clone(),
                                addr,
                                listening_port,
                            );
                            let _ = event_tx.send(ConnectedEvent::PairingRequest {
                                fingerprint: fingerprint.clone(),
                                device_name,
                                device_id,
                            });
                            // Don't send any response - the trust confirmation will be sent
                            // on a new stream when the user trusts via the UI
                        } else {
                            debug!("Received Handshake from trusted peer: {}", device_name);
                            // Update device_id for this trusted peer if it's missing or changed
                            if let Err(e) = key_store.write().trust_peer(
                                fingerprint.clone(),
                                Some(device_id.clone()),
                                Some(device_name.clone()),
                            ) {
                                error!("Failed to update trusted peer info: {}", e);
                            }

                            // Emit DeviceFound to refresh UI with trusted status
                            let known_device = discovery.get_device_by_id(&device_id);
                            let resolved_type = known_device
                                .as_ref()
                                .map(|dev| dev.device_type)
                                .unwrap_or(DeviceType::Unknown);
                            let resolved_port = known_device
                                .as_ref()
                                .map(|dev| dev.port)
                                .filter(|port| *port != 0)
                                .unwrap_or_else(|| {
                                    if listening_port != 0 {
                                        listening_port
                                    } else {
                                        addr.port()
                                    }
                                });
                            let device = Device::new_with_version(
                                device_id.clone(),
                                device_name.clone(),
                                addr.ip(),
                                resolved_port,
                                resolved_type,
                                protocol_version,
                            );
                            let _ = upsert_connected_device_guarded(
                                &discovery,
                                &key_store,
                                device.clone(),
                                &fingerprint,
                            );
                            let _ = event_tx.send(ConnectedEvent::DeviceFound(device));

                            // ALSO emit PairingRequest even if trusted.
                            // This signals to the UI that an *active connection attempt* is happening,
                            // allowing it to clear any "locally unpaired" / hidden state if necessary.
                            // The UI should auto-accept this if the device is already trusted.
                            let _ = event_tx.send(ConnectedEvent::PairingRequest {
                                fingerprint: fingerprint.clone(),
                                device_name: device_name.clone(),
                                device_id: device_id.clone(),
                            });

                            // Register alias for the active connection if port differs
                            if listening_port != 0 && listening_port != addr.port() {
                                let listening_addr = SocketAddr::new(addr.ip(), listening_port);
                                transport.register_connection_alias(addr, listening_addr);
                            }

                            if let Some(mut send) = send_stream.take() {
                                let msg = Message::HandshakeAck {
                                    device_id: local_id.clone(),
                                    device_name: local_name.read().clone(),
                                    protocol_version: crate::PROTOCOL_VERSION,
                                };
                                if let Ok(data) = if protocol_version <= 2 {
                                    crate::codec::encode_v1_handshake_ack(
                                        &local_id,
                                        &local_name.read(),
                                    )
                                } else {
                                    crate::codec::encode_message(&msg, protocol_version)
                                } {
                                    let len_bytes = (data.len() as u32).to_be_bytes();
                                    if send.write_all(&len_bytes).await.is_ok() {
                                        let _ = send.write_all(&data).await;
                                    }
                                    let _ = send.finish();
                                }
                            }
                        }
                    }
                    Message::HandshakeAck {
                        device_id: remote_device_id,
                        device_name,
                        protocol_version,
                    } => {
                        let mut send_stream = send_stream;
                        info!("Received HandshakeAck from {}", device_name);

                        // Take a single KeyStore snapshot to avoid inconsistent state
                        let (is_trusted, is_unpaired) = {
                            let ks = key_store.read();
                            (ks.is_trusted(&fingerprint), ks.is_unpaired(&fingerprint))
                        };
                        let pending_entry = {
                            let hs = pending_handshakes.read();
                            hs.iter()
                                .find(|(k, _)| k.ip() == addr.ip())
                                .map(|(_, v)| v.clone())
                        };
                        let has_pending = pending_entry.is_some();

                        // If WE initiated the pairing (pending outbound handshake),
                        // auto-trust the ack regardless of unpaired status.
                        // The is_unpaired guard only applies to INCOMING connections
                        // where we did NOT initiate the pairing.
                        if !is_trusted && has_pending {
                            // Security: fail closed — see the Handshake branch.
                            let pending_fp_matches = match &pending_entry {
                                Some(pending) => pending
                                    .fingerprint
                                    .as_ref()
                                    .is_some_and(|expected_fp| *expected_fp == fingerprint),
                                None => false,
                            };

                            if pending_fp_matches {
                                info!(
                                    "Auto-trusting peer from HandshakeAck: {} - {} (pending outbound handshake)",
                                    device_name, fingerprint,
                                );

                                // Write trust *before* removing the pending
                                // entry — see the Handshake branch.
                                if let Err(e) = key_store.write().trust_peer(
                                    fingerprint.clone(),
                                    Some(remote_device_id.clone()),
                                    Some(device_name.clone()),
                                ) {
                                    error!("Failed to auto-trust peer: {}", e);
                                }

                                pending_handshakes
                                    .write()
                                    .retain(|k, _| k.ip() != addr.ip());

                                let known_device = discovery.get_device_by_id(&remote_device_id);
                                let resolved_type = known_device
                                    .as_ref()
                                    .map(|dev| dev.device_type)
                                    .unwrap_or(DeviceType::Unknown);
                                let resolved_port = known_device
                                    .as_ref()
                                    .map(|dev| dev.port)
                                    .filter(|port| *port != 0)
                                    .unwrap_or(addr.port());
                                let d = Device::new_with_version(
                                    remote_device_id,
                                    device_name.clone(),
                                    addr.ip(),
                                    resolved_port,
                                    resolved_type,
                                    protocol_version,
                                );
                                let _ = upsert_connected_device_guarded(
                                    &discovery,
                                    &key_store,
                                    d.clone(),
                                    &fingerprint,
                                );
                                let _ = event_tx.send(ConnectedEvent::DeviceFound(d));

                                if let Some(mut send) = send_stream.take() {
                                    let msg = Message::HandshakeAck {
                                        device_id: local_id.clone(),
                                        device_name: local_name.read().clone(),
                                        protocol_version: crate::PROTOCOL_VERSION,
                                    };
                                    if let Ok(data) = if protocol_version <= 2 {
                                        crate::codec::encode_v1_handshake_ack(
                                            &local_id,
                                            &local_name.read(),
                                        )
                                    } else {
                                        crate::codec::encode_message(&msg, protocol_version)
                                    } {
                                        let len_bytes = (data.len() as u32).to_be_bytes();
                                        if send.write_all(&len_bytes).await.is_ok() {
                                            let _ = send.write_all(&data).await;
                                        }
                                        let _ = send.finish();
                                    }
                                }

                                continue;
                            }
                        }

                        // If unpaired, require re-approval (incoming connection, not our pending handshake)
                        if is_unpaired {
                            info!(
                                "Received HandshakeAck from UNPAIRED peer (requires re-approval): {} - {}",
                                device_name, fingerprint
                            );
                            // Unsolicited ack: no Handshake payload → no claimed
                            // listening port; the courtesy reject note can then
                            // only use the connection address (port 0 disables it).
                            record_pending_pairing_request(
                                &pending_pairing_requests,
                                remote_device_id.clone(),
                                fingerprint.clone(),
                                addr,
                                0,
                            );
                            let _ = event_tx.send(ConnectedEvent::PairingRequest {
                                fingerprint: fingerprint.clone(),
                                device_name,
                                device_id: remote_device_id,
                            });
                            continue;
                        }

                        if !is_trusted {
                            warn!(
                                "Received unsolicited HandshakeAck from {} ({}) - ignoring (no pending outbound handshake)",
                                device_name, fingerprint
                            );
                        } else {
                            if let Err(e) = key_store.write().trust_peer(
                                fingerprint.clone(),
                                Some(remote_device_id.clone()),
                                Some(device_name.clone()),
                            ) {
                                error!("Failed to update trusted peer info on Ack: {}", e);
                            }

                            let known_device = discovery.get_device_by_id(&remote_device_id);
                            let resolved_type = known_device
                                .as_ref()
                                .map(|dev| dev.device_type)
                                .unwrap_or(DeviceType::Unknown);
                            let resolved_port = known_device
                                .as_ref()
                                .map(|dev| dev.port)
                                .filter(|port| *port != 0)
                                .unwrap_or(addr.port());
                            let d = Device::new_with_version(
                                remote_device_id,
                                device_name,
                                addr.ip(),
                                resolved_port,
                                resolved_type,
                                protocol_version,
                            );
                            // Update discovery with trusted connection info
                            let _ = upsert_connected_device_guarded(
                                &discovery,
                                &key_store,
                                d.clone(),
                                &fingerprint,
                            );
                            let _ = event_tx.send(ConnectedEvent::DeviceFound(d));
                        }
                    }
                    Message::HandshakeReject { device_id, reason } => {
                        let reason = reason.unwrap_or_else(|| "rejected".to_string());
                        let device_name = key_store
                            .read()
                            .get_peer_name(&fingerprint)
                            .unwrap_or_else(|| device_id.clone());

                        info!(
                            "Received HandshakeReject from {} ({}): {}",
                            device_name, device_id, reason
                        );

                        // Only the connection's authenticated fingerprint may
                        // invalidate pairing state. A claimed `device_id` alone
                        // is unauthenticated: honoring it would let any LAN
                        // peer cancel another device's pending request (the
                        // ids are broadcast via mDNS).
                        let rejected_active_request =
                            has_pending_pairing_request(&pending_pairing_requests, &fingerprint);

                        clear_pending_pairing_state(
                            &pending_handshakes,
                            &pending_pairing_requests,
                            None,
                            Some(&fingerprint),
                            Some(addr),
                        );

                        if rejected_active_request
                            && let Err(e) = key_store.write().remove_peer(&fingerprint)
                        {
                            warn!(
                                "Failed to roll back trust after pairing reject from {}: {}",
                                device_id, e
                            );
                        }

                        // Invalidate connection to ensure clean state. Deliberately NOT
                        // "unpaired": the remote must not interpret this close as an
                        // unpair signal (it is a pairing rejection, not an unpair).
                        transport
                            .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_REJECTED);

                        let _ = event_tx.send(ConnectedEvent::PairingRejected {
                            device_name,
                            device_id,
                            reason,
                            // Authenticated identity of the rejecting
                            // connection; UIs must gate state changes on it
                            // (the other fields are peer-claimed metadata).
                            fingerprint: fingerprint.clone(),
                        });
                    }
                    Message::Clipboard { text } => {
                        // No clipboard size limit — accept any size (user requested).
                        // Single KeyStore snapshot for trust check + name lookup
                        let (is_trusted, from_device) = {
                            let ks = key_store.read();
                            let trusted = ks.is_trusted(&fingerprint);
                            let name = ks
                                .get_peer_name(&fingerprint)
                                .unwrap_or_else(|| "Unknown".to_string());
                            (trusted, name)
                        };
                        if is_trusted {
                            let _ = event_tx.send(ConnectedEvent::ClipboardReceived {
                                content: text,
                                from_device,
                            });
                        } else {
                            warn!(
                                "Ignored clipboard from untrusted peer {} at {}",
                                fingerprint, addr
                            );
                        }
                    }
                    Message::MediaControl(media_msg) => {
                        // Single KeyStore snapshot for trust check + name lookup
                        let (is_trusted, from_device, peer_device_id) = {
                            let ks = key_store.read();
                            let trusted = ks.is_trusted(&fingerprint);
                            let peer = ks.get_peer_info(&fingerprint);
                            let name = peer
                                .as_ref()
                                .and_then(|p| p.name.clone())
                                .unwrap_or_else(|| "Unknown".to_string());
                            let device_id = peer.and_then(|p| p.device_id);
                            (trusted, name, device_id)
                        };
                        if is_trusted {
                            if let Some(device_id) = peer_device_id
                                && let Some(device) = discovery.get_device_by_id(&device_id)
                                && let Some(ip) = device.ip_addr()
                                && device.port != 0
                            {
                                let listening_addr = SocketAddr::new(ip, device.port);
                                if listening_addr != addr {
                                    transport.register_connection_alias(addr, listening_addr);
                                }
                            }

                            let _ = event_tx.send(ConnectedEvent::MediaControl {
                                from_device,
                                event: media_msg,
                            });
                        }
                    }
                    Message::Telephony(telephony_msg) => {
                        // Single KeyStore snapshot for trust check + name lookup
                        let (is_trusted, from_device) = {
                            let ks = key_store.read();
                            let trusted = ks.is_trusted(&fingerprint);
                            let name = ks
                                .get_peer_name(&fingerprint)
                                .unwrap_or_else(|| "Unknown".to_string());
                            (trusted, name)
                        };
                        if is_trusted {
                            let _ = event_tx.send(ConnectedEvent::Telephony {
                                from_device,
                                from_ip: addr.ip().to_string(),
                                from_port: addr.port(),
                                message: telephony_msg,
                            });
                        }
                    }
                    Message::RemoteCommand(remote_msg) => {
                        // Single KeyStore snapshot for trust check + name lookup
                        let (is_trusted, from_device) = {
                            let ks = key_store.read();
                            let trusted = ks.is_trusted(&fingerprint);
                            let name = ks
                                .get_peer_name(&fingerprint)
                                .unwrap_or_else(|| "Unknown".to_string());
                            (trusted, name)
                        };
                        if is_trusted {
                            let _ = event_tx.send(ConnectedEvent::RemoteCommand {
                                from_device,
                                event: remote_msg,
                            });
                        } else {
                            warn!(
                                "Ignoring RemoteCommand from untrusted peer {} (fingerprint {})",
                                addr, fingerprint
                            );
                        }
                    }
                    Message::DeviceUnpaired {
                        device_id: claimed_device_id,
                    } => {
                        // Security fix (#2): Do NOT trust the sender's claimed device_id.
                        // The TLS fingerprint is the only authenticated identity — use it
                        // to look up the real device_id from our keystore.  A malicious
                        // peer could send any device_id in the message to try to unpair
                        // a different device on our side.
                        //
                        // Security fix (#3): ignore notices from fingerprints we have
                        // never seen.  Any LAN device can complete a TLS handshake, so
                        // honoring unknown senders would let an attacker inject fake
                        // "device unpaired" UI events with arbitrary names and pollute
                        // the keystore with junk Unpaired records.
                        let known_peer = { key_store.read().get_peer_info(&fingerprint) };
                        let Some(info) = known_peer else {
                            warn!(
                                "Ignoring DeviceUnpaired from unknown fingerprint {} (claimed device '{}')",
                                fingerprint, claimed_device_id
                            );
                            continue;
                        };

                        let (resolved_device_id, device_name) = {
                            let did = info
                                .device_id
                                .clone()
                                .unwrap_or_else(|| claimed_device_id.clone());
                            let name = info.name.clone().unwrap_or_else(|| did.clone());

                            if info.device_id.as_deref() != Some(&claimed_device_id) {
                                warn!(
                                    "DeviceUnpaired: sender claimed device_id '{}' but \
                                     fingerprint {} maps to device_id '{}'.  Using \
                                     authenticated id.",
                                    claimed_device_id, fingerprint, did
                                );
                            }
                            (did, name)
                        };

                        info!(
                            "Device {} unpaired (requires re-pairing)",
                            resolved_device_id
                        );
                        if let Err(e) = key_store.write().unpair_peer(fingerprint.clone()) {
                            error!("Failed to mark peer as unpaired: {}", e);
                        }

                        // Mark as notified so we don't send an unpair notification back
                        // to the peer that just told us they unpaired
                        notified_unpairs.write().insert(resolved_device_id.clone());

                        // Invalidate connection to ensure clean state on both sides
                        transport
                            .invalidate_connection(&addr, QuicTransport::CLOSE_REASON_UNPAIRED);

                        let _ = event_tx.send(ConnectedEvent::DeviceUnpaired {
                            device_id: resolved_device_id,
                            device_name,
                        });
                    }

                    Message::Hello {
                        device_id,
                        device_name,
                        listening_port,
                    } => {
                        // One-way keepalive from a peer warming its path to us.
                        // Deliberately NOT a Handshake: no pairing request, no
                        // DeviceFound event, no ack, and no trust changes.
                        //
                        // The only effect is a connection alias (sender's listen
                        // address -> this inbound connection) so our sends can
                        // reuse the existing connection instead of dialing into
                        // a firewall. Aliases are registered for any non-blocked
                        // sender — including not-yet-paired peers, so a first
                        // pairing handshake can ride back over this reverse path
                        // (strict `connect` re-verifies trust before ever reusing
                        // an alias, so an untrusted alias cannot satisfy a
                        // trusted send).
                        let blocked = key_store.read().is_blocked(&fingerprint);
                        if blocked {
                            debug!(
                                "Ignoring Hello from blocked peer {} ({})",
                                device_name, addr
                            );
                        } else {
                            if listening_port != 0 && listening_port != addr.port() {
                                let listening_addr = SocketAddr::new(addr.ip(), listening_port);
                                transport.register_connection_alias(addr, listening_addr);
                            }
                            debug!(
                                "Hello from peer {} ({}) — reverse connection registered",
                                device_name, device_id
                            );
                        }
                    }

                    _ => {}
                }
            }
        });
        self.background_tasks.write().push(h);

        // Handle Filesystem Streams
        let fs_provider_clone = self.fs_provider.clone();
        let key_store_fs = self.key_store.clone();
        let fs_semaphore = self.fs_stream_semaphore.clone();

        let h = tokio::spawn(async move {
            while let Some((fingerprint, mut send, mut recv)) = fs_rx.recv().await {
                let is_trusted = key_store_fs.read().is_trusted(&fingerprint);
                if !is_trusted {
                    error!(
                        "Rejected Filesystem Stream from untrusted peer: {}",
                        fingerprint
                    );
                    // Send an error response so the peer doesn't hang
                    if let Err(e) = crate::file_transfer::send_message(
                        &mut send,
                        &crate::filesystem::FilesystemMessage::Error {
                            message: format!(
                                "Filesystem access denied: peer {} is not trusted",
                                fingerprint
                            ),
                        },
                        1,
                    )
                    .await
                    {
                        warn!("Failed to send FS rejection: {}", e);
                    }
                    continue;
                }

                let provider_ref = fs_provider_clone.clone();
                let sem = fs_semaphore.clone();
                let peer_fingerprint = fingerprint.clone();

                // Apply backpressure before spawning so a peer cannot create
                // an unbounded number of tasks waiting for the semaphore.
                let permit = match sem.acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => {
                        warn!("FS stream semaphore closed");
                        continue;
                    }
                };

                tokio::spawn(async move {
                    let _permit = permit;
                    use crate::filesystem::FilesystemMessage;

                    loop {
                        let msg: Result<(FilesystemMessage, crate::codec::WireFormat)> =
                            crate::file_transfer::recv_message_with_limit(
                                &mut recv,
                                16 * 1024 * 1024,
                            )
                            .await;
                        match msg {
                            Ok((req, wire_format)) => {
                                let response_version = match wire_format {
                                    crate::codec::WireFormat::V1Json => 1,
                                    crate::codec::WireFormat::Postcard => crate::PROTOCOL_VERSION,
                                };
                                let provider = provider_ref.clone();
                                let peer_fp = peer_fingerprint.clone();
                                let response = tokio::task::spawn_blocking(move || {
                                    let lock = provider.read();
                                    if let Some(p) = lock.as_ref() {
                                        match req {
                                            FilesystemMessage::ListDirRequest { path } => {
                                                match p.list_dir_for(&peer_fp, &path) {
                                                    Ok(entries) => {
                                                        FilesystemMessage::ListDirResponse {
                                                            entries,
                                                        }
                                                    }
                                                    Err(e) => FilesystemMessage::Error {
                                                        message: e.to_string(),
                                                    },
                                                }
                                            }
                                            FilesystemMessage::ReadFileRequest {
                                                path,
                                                offset,
                                                size,
                                            } => match p.read_file_for(&peer_fp, &path, offset, size) {
                                                Ok(data) => {
                                                    FilesystemMessage::ReadFileResponse { data }
                                                }
                                                Err(e) => FilesystemMessage::Error {
                                                    message: e.to_string(),
                                                },
                                            },
                                            FilesystemMessage::WriteFileRequest {
                                                path,
                                                offset: _,
                                                data: _,
                                            } => {
                                                // C4: Remote writes under $HOME are too dangerous.
                                                // A trusted peer could overwrite ~/.ssh/authorized_keys,
                                                // ~/.bashrc, crontabs, etc. Reject all remote writes
                                                // until an explicit allowlist / user-confirmation flow
                                                // is implemented.
                                                warn!(
                                                    "Rejected WriteFileRequest for '{}' — remote writes are disabled for security",
                                                    path
                                                );
                                                FilesystemMessage::Error {
                                                    message: "Remote file writes are disabled for security reasons".to_string(),
                                                }
                                            }
                                            FilesystemMessage::GetMetadataRequest { path } => {
                                                match p.get_metadata_for(&peer_fp, &path) {
                                                    Ok(entry) => {
                                                        FilesystemMessage::GetMetadataResponse {
                                                            entry,
                                                        }
                                                    }
                                                    Err(e) => FilesystemMessage::Error {
                                                        message: e.to_string(),
                                                    },
                                                }
                                            }
                                            FilesystemMessage::GetThumbnailRequest { path } => {
                                                match p.get_thumbnail_for(&peer_fp, &path) {
                                                    Ok(data) => {
                                                        FilesystemMessage::GetThumbnailResponse {
                                                            data,
                                                        }
                                                    }
                                                    Err(e) => FilesystemMessage::Error {
                                                        message: e.to_string(),
                                                    },
                                                }
                                            }
                                            _ => FilesystemMessage::Error {
                                                message: "Not implemented".to_string(),
                                            },
                                        }
                                    } else {
                                        FilesystemMessage::Error {
                                            message: "No filesystem provider registered"
                                                .to_string(),
                                        }
                                    }
                                })
                                .await;

                                match response {
                                    Ok(resp_msg) => {
                                        if let Err(e) = crate::file_transfer::send_message(
                                            &mut send,
                                            &resp_msg,
                                            response_version,
                                        )
                                        .await
                                        {
                                            warn!("Failed to send FS response: {}", e);
                                            break;
                                        }
                                    }
                                    Err(e) => {
                                        error!("FS Handler panicked: {}", e);
                                        break;
                                    }
                                }
                            }
                            Err(_) => break, // Stream closed
                        }
                    }
                });
            }
        });
        self.background_tasks.write().push(h);

        // Handle File Streams
        let event_tx = self.event_tx.clone();
        let download_dir_lock = self.download_dir.clone();
        let key_store_files = self.key_store.clone();
        let pending_transfers = self.pending_transfers.clone();
        let active_incoming_transfers = self.active_incoming_transfers.clone();
        let approved_batches = self.approved_batches.clone();
        let incoming_file_semaphore = Arc::new(tokio::sync::Semaphore::new(
            MAX_CONCURRENT_INCOMING_TRANSFERS,
        ));
        let h = tokio::spawn(async move {
            let key_store = key_store_files;
            while let Some((fingerprint, send, recv)) = file_rx.recv().await {
                let is_trusted = key_store.read().is_trusted(&fingerprint);

                // Always reject blocked peers
                if key_store.read().is_blocked(&fingerprint) {
                    error!("Rejected File Stream from blocked peer: {}", fingerprint);
                    continue;
                }

                let transfer_permit = match incoming_file_semaphore.clone().acquire_owned().await {
                    Ok(permit) => permit,
                    Err(_) => {
                        warn!("Incoming transfer semaphore closed");
                        continue;
                    }
                };

                let event_tx = event_tx.clone();
                let download_dir = download_dir_lock.read().clone();
                let fingerprint_clone = fingerprint.clone();
                let approved_batches_clone = approved_batches.clone();
                // Paired (trusted) devices auto-accept file transfers;
                // unpaired devices get an accept/decline prompt.
                let should_auto_accept = is_trusted;
                let pending = pending_transfers.clone();
                let peer_name = key_store
                    .read()
                    .get_peer_name(&fingerprint)
                    .unwrap_or_else(|| "Unknown device".to_string());

                let active_incoming = active_incoming_transfers.clone();
                tokio::spawn(async move {
                    let _transfer_permit = transfer_permit;
                    let transfer_id = uuid::Uuid::new_v4().to_string();
                    let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();

                    let tid = transfer_id.clone();
                    let p_peer = peer_name.clone();
                    let p_fingerprint = fingerprint_clone.clone();
                    let p_tx = event_tx.clone();

                    // Bridge progress events
                    tokio::spawn(async move {
                        while let Some(p) = progress_rx.recv().await {
                            match p {
                                TransferProgress::Pending {
                                    filename,
                                    total_size,
                                    ..
                                } => {
                                    // Emit TransferRequest for user approval
                                    let _ = p_tx.send(ConnectedEvent::TransferRequest {
                                        id: tid.clone(),
                                        filename,
                                        size: total_size,
                                        from_device: p_peer.clone(),
                                        from_fingerprint: p_fingerprint.clone(),
                                    });
                                }
                                TransferProgress::Starting {
                                    filename,
                                    total_size,
                                } => {
                                    let _ = p_tx.send(ConnectedEvent::TransferStarting {
                                        id: tid.clone(),
                                        filename,
                                        total_size,
                                        peer_device: p_peer.clone(),
                                        direction: TransferDirection::Incoming,
                                    });
                                }
                                TransferProgress::Progress {
                                    bytes_transferred,
                                    total_size,
                                } => {
                                    let _ = p_tx.send(ConnectedEvent::TransferProgress {
                                        id: tid.clone(),
                                        bytes_transferred,
                                        total_size,
                                    });
                                }
                                TransferProgress::Completed { filename, .. } => {
                                    let _ = p_tx.send(ConnectedEvent::TransferCompleted {
                                        id: tid.clone(),
                                        filename,
                                    });
                                }
                                TransferProgress::Failed { error } => {
                                    let _ = p_tx.send(ConnectedEvent::TransferFailed {
                                        id: tid.clone(),
                                        error,
                                    });
                                }
                                TransferProgress::Cancelled => {
                                    let _ = p_tx.send(ConnectedEvent::TransferFailed {
                                        id: tid.clone(),
                                        error: "Cancelled".into(),
                                    });
                                }
                            }
                        }
                    });

                    // Create accept channel for user confirmation if not auto-accepting
                    let accept_rx = if !should_auto_accept {
                        let (tx, rx) = oneshot::channel();
                        pending.write().insert(transfer_id.clone(), tx);
                        Some(rx)
                    } else {
                        None
                    };

                    // Create cancel flag for incoming transfer
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    active_incoming
                        .write()
                        .insert(transfer_id.clone(), cancel_flag.clone());

                    // Handle incoming file with auto-accept preference
                    let result = FileTransfer::handle_incoming(
                        send,
                        recv,
                        download_dir,
                        IncomingTransferConfig {
                            progress_tx: Some(progress_tx),
                            auto_accept: should_auto_accept,
                            accept_rx,
                            cancel_flag: Some(cancel_flag),
                            approved_batches: Some(approved_batches_clone),
                        },
                    )
                    .await;

                    // Clean up the cancel flag
                    active_incoming.write().remove(&transfer_id);
                    // H3: Always clean up the pending transfer entry regardless of
                    // success/failure/timeout to prevent stale entries from accumulating.
                    pending.write().remove(&transfer_id);

                    if let Err(e) = result {
                        let is_cancelled = matches!(
                            &e,
                            ConnectedError::TransferFailed(msg)
                                if msg.eq_ignore_ascii_case("cancelled")
                                    || msg.eq_ignore_ascii_case("cancelled by receiver")
                        );

                        if is_cancelled {
                            return;
                        }

                        error!("File receive failed: {}", e);
                        let _ = event_tx.send(ConnectedEvent::TransferFailed {
                            id: transfer_id,
                            error: e.to_string(),
                        });
                    }
                });
            }
        });
        self.background_tasks.write().push(h);

        // Handle remote-input streams. One long-lived stream per peer; a new
        // stream from the same authenticated peer replaces the old one (phones
        // may reconnect before the old QUIC stream has fully drained).
        let input_event_tx = self.event_tx.clone();
        let input_key_store = self.key_store.clone();
        let input_enabled = self.remote_input_enabled.clone();
        let h = tokio::spawn(async move {
            type ActiveInput = (oneshot::Sender<()>, tokio::task::JoinHandle<()>);
            let mut active: HashMap<String, ActiveInput> = HashMap::new();
            // Input injection is machine-global. Only one peer may control
            // the desktop at a time; a second phone gets an AlreadyActive
            // denial and retries while its panel remains open.
            let session_slot = Arc::new(tokio::sync::Semaphore::new(1));
            while let Some((addr, fingerprint, send, recv, permit)) = input_rx.recv().await {
                if !input_key_store.read().is_trusted(&fingerprint) {
                    warn!(
                        "Dropping remote-input stream from untrusted peer {} ({})",
                        fingerprint, addr
                    );
                    continue;
                }

                // Finish the old stream's `SessionEnded` before starting the
                // replacement. Otherwise the end event can arrive after the
                // new `SessionStarted`, leaving a desktop portal session open
                // for a stream that no longer exists.
                if let Some((cancel, handle)) = active.remove(&fingerprint) {
                    let _ = cancel.send(());
                    // The handler normally exits immediately on cancel. Bound
                    // the wait so a wedged peer cannot block its replacement.
                    let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
                }
                let (cancel_tx, cancel_rx) = oneshot::channel();
                let session_id = next_input_session_id();

                let active_key = fingerprint.clone();
                let event_tx = input_event_tx.clone();
                let key_store = input_key_store.clone();
                let enabled = input_enabled.clone();
                let session_slot = session_slot.clone();
                let handle = tokio::spawn(async move {
                    let _permit = permit;
                    handle_remote_input_stream(
                        session_id,
                        addr,
                        fingerprint,
                        send,
                        recv,
                        enabled,
                        key_store,
                        event_tx,
                        cancel_rx,
                        session_slot,
                    )
                    .await;
                });
                active.insert(active_key, (cancel_tx, handle));
            }
        });
        self.background_tasks.write().push(h);

        Ok(())
    }
}

impl ConnectedClient {
    pub async fn shutdown(&self) {
        info!("Shutting down ConnectedClient...");

        self.stop_all_remote_input();

        // Cancel pairing mode timeout if active
        if let Some(handle) = self.pairing_mode_handle.write().take() {
            handle.abort();
        }

        // Shutdown transport (closes connections)
        self.transport.shutdown().await;

        // Shutdown discovery (unregisters mDNS, stops threads)
        self.discovery.shutdown();

        // Abort remaining background tasks (cleanup loops, dispatchers) so
        // repeated init/shutdown cycles don't leak tasks and Arcs.
        let handles: Vec<tokio::task::JoinHandle<()>> = {
            let mut guard = self.background_tasks.write();
            std::mem::take(&mut *guard)
        };
        for handle in handles {
            handle.abort();
        }

        info!("ConnectedClient shutdown complete");
    }

    pub async fn broadcast_clipboard(&self, text: String) -> Result<usize> {
        let devices = self.get_discovered_devices();

        let mut tasks = Vec::new();
        let transport = self.transport.clone();
        let key_store = self.key_store.clone();

        for device in devices {
            if let Some(ip) = device.ip_addr() {
                let port = device.port;
                let txt = text.clone();
                let t = transport.clone();
                let ks = key_store.clone();

                tasks.push(tokio::spawn(async move {
                    let addr = SocketAddr::new(ip, port);

                    // Establish the connection / open a stream FIRST so the TLS
                    // fingerprint is available for the trust check. Without a live
                    // connection (e.g. after restart) the cache is empty and the
                    // fingerprint would be None, skipping every device.
                    let (mut send, _recv) = match t
                        .open_stream(addr, QuicTransport::STREAM_TYPE_CONTROL)
                        .await
                    {
                        Ok(stream) => stream,
                        Err(e) => {
                            debug!("Failed to open stream to {}: {}", addr, e);
                            return false;
                        }
                    };

                    // Verify trust via TLS certificate fingerprint (not spoofable mDNS device IDs)
                    let fingerprint = t.get_connection_fingerprint(addr).await;
                    match fingerprint {
                        Some(ref fp) if ks.read().is_trusted(fp) => {
                            // Trusted via TLS fingerprint — safe to send
                        }
                        Some(ref fp) => {
                            debug!(
                                "Skipping broadcast to {} — untrusted fingerprint {}",
                                addr, fp
                            );
                            let _ = send.finish();
                            return false;
                        }
                        None => {
                            debug!(
                                "Skipping broadcast to {} — no TLS fingerprint available",
                                addr
                            );
                            let _ = send.finish();
                            return false;
                        }
                    }

                    let msg = Message::Clipboard { text: txt };
                    if let Ok(data) = crate::codec::encode_message(&msg, device.protocol_version) {
                        let len_bytes = (data.len() as u32).to_be_bytes();
                        let _ = send.write_all(&len_bytes).await;
                        let _ = send.write_all(&data).await;
                        let _ = send.finish();
                        return true;
                    }
                    false
                }));
            }
        }

        let mut sent_count = 0;
        for task in tasks {
            if let Ok(success) = task.await
                && success
            {
                sent_count += 1;
            }
        }
        Ok(sent_count)
    }
}

/// IPv4 source address the OS uses for off-link traffic.
///
/// Connecting a UDP socket asks the routing table which local address would be used.
/// This is the most reliable way to distinguish the real LAN adapter from a virtual one.
fn default_route_ipv4() -> Option<IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(IpAddr::V4(ip)),
        _ => None,
    }
}

/// Name of the interface that owns `ip`, if it is still present.
pub(crate) fn local_interface_name(ip: IpAddr) -> Option<String> {
    if_addrs::get_if_addrs()
        .ok()?
        .into_iter()
        .find(|iface| iface.ip() == ip)
        .map(|iface| iface.name)
}

pub fn get_local_ip() -> Option<IpAddr> {
    let ifaces = if_addrs::get_if_addrs().ok()?;

    let excluded_names = [
        "vethernet",
        "wsl",
        "virtual",
        "vbox",
        "vmware",
        "docker",
        "tap",
        "tun",
        "utun",
        "ppp",
        "br-",
        "veth",
        "virbr",
        "wg",
        "ipsec",
        "vpn",
        "nordlynx",
        "proton",
        "mullvad",
        "wireguard",
        "tailscale",
        "zerotier",
        "openvpn",
        "hamachi",
        "radmin",
        "rmnet",
        "r_rmnet",
        "rev_rmnet",
        "ccmni",
        "dummy",
        "p2p",
        "clat",
    ];

    // Filter for IPv4 and non-loopback on interfaces that can actually carry
    // peer traffic for this app.
    let ipv4_ifaces: Vec<_> = ifaces
        .into_iter()
        .filter(|iface| {
            let name = iface.name.to_lowercase();
            !iface.is_loopback()
                && iface.ip().is_ipv4()
                && !iface.ip().to_string().starts_with("127.")
                && !excluded_names
                    .iter()
                    .any(|excluded| name.contains(excluded))
        })
        .collect();

    // Prefer the interface the OS actually routes through.
    if let Some(default_ip) = default_route_ipv4()
        && ipv4_ifaces.iter().any(|iface| iface.ip() == default_ip)
    {
        return Some(default_ip);
    }

    // Priority 1: Physical-looking interfaces (wlan, eth, en, wi-fi)
    // EXCLUDING virtual adapters (vethernet, wsl, virtual, etc.)
    let priority_names = ["wlan", "eth", "en", "wi-fi", "ethernet"];
    let virtual_names = excluded_names;

    ipv4_ifaces
        .iter()
        .find(|iface| {
            let name = iface.name.to_lowercase();
            let is_virtual = virtual_names.iter().any(|v| name.contains(v));
            let is_priority = priority_names.iter().any(|p| name.contains(p));
            is_priority && !is_virtual
        })
        .or_else(|| {
            // Priority 2: 192.168.x.x (Most common home LAN)
            ipv4_ifaces.iter().find(|iface| {
                if let IpAddr::V4(ipv4) = iface.ip() {
                    let octets = ipv4.octets();
                    octets[0] == 192 && octets[1] == 168
                } else {
                    false
                }
            })
        })
        .or_else(|| {
            // Priority 3: 10.x.x.x (Enterprise LAN, but also some VPNs)
            ipv4_ifaces.iter().find(|iface| {
                if let IpAddr::V4(ipv4) = iface.ip() {
                    let octets = ipv4.octets();
                    octets[0] == 10
                } else {
                    false
                }
            })
        })
        .or_else(|| {
            // Priority 4: 172.16-31.x.x (Often Docker/WSL, so lower priority)
            ipv4_ifaces.iter().find(|iface| {
                if let IpAddr::V4(ipv4) = iface.ip() {
                    let octets = ipv4.octets();
                    octets[0] == 172 && octets[1] >= 16 && octets[1] <= 31
                } else {
                    false
                }
            })
        })
        .map(|iface| iface.ip())
        .or_else(|| {
            // Fallback to any IPv4
            ipv4_ifaces.first().map(|iface| iface.ip())
        })
}

fn spawn_remote_input_worker(
    transport: Arc<QuicTransport>,
    key_store: Arc<RwLock<KeyStore>>,
    addr: SocketAddr,
    rx: mpsc::Receiver<RemoteInputCommand>,
    active: Arc<AtomicBool>,
) -> Result<tokio::task::JoinHandle<()>> {
    let handle = tokio::runtime::Handle::try_current().map_err(|_| {
        ConnectedError::InitializationError(
            "Remote input requires a Tokio runtime context".to_string(),
        )
    })?;
    Ok(handle.spawn(run_remote_input_worker(
        transport, key_store, addr, rx, active,
    )))
}

async fn run_remote_input_worker(
    transport: Arc<QuicTransport>,
    key_store: Arc<RwLock<KeyStore>>,
    addr: SocketAddr,
    mut rx: mpsc::Receiver<RemoteInputCommand>,
    active: Arc<AtomicBool>,
) {
    let mut stream: Option<(quinn::SendStream, quinn::RecvStream)> = None;
    let mut retry_after = Instant::now();
    // Commands pulled in from the channel that did not fit in the current
    // batch. Keeping them here (instead of dropping the excess) preserves
    // ordering, especially the release half of a mouse-button pair.
    let mut deferred: std::collections::VecDeque<RemoteInputCommand> =
        std::collections::VecDeque::new();

    loop {
        let command = if let Some(command) = deferred.pop_front() {
            Some(command)
        } else if stream.is_none() {
            // Retry the handshake on a timer while the phone's control panel
            // is open. This lets the session connect as soon as remote input
            // is enabled on the desktop, instead of waiting for the next touch
            // (which would be dropped by the failed session).
            let wait = retry_after.saturating_duration_since(Instant::now());
            tokio::select! {
                command = rx.recv() => match command {
                    Some(command) => Some(command),
                    None => break,
                },
                _ = tokio::time::sleep(wait) => None,
            }
        } else {
            match rx.recv().await {
                Some(command) => Some(command),
                None => break,
            }
        };

        let Some(command) = command else {
            match open_remote_input_stream(&transport, &key_store, addr).await {
                Ok(new_stream) => {
                    info!("Remote-input session established with {}", addr);
                    stream = Some(new_stream);
                    active.store(true, Ordering::Release);
                    retry_after = Instant::now();
                }
                Err(error) => {
                    debug!("Remote input to {} unavailable: {}", addr, error);
                    active.store(false, Ordering::Release);
                    retry_after = Instant::now() + REMOTE_INPUT_RETRY_DELAY;
                }
            }
            continue;
        };

        match command {
            RemoteInputCommand::Stop => break,
            RemoteInputCommand::Start => {
                if stream.is_none() && Instant::now() >= retry_after {
                    match open_remote_input_stream(&transport, &key_store, addr).await {
                        Ok(new_stream) => {
                            info!("Remote-input session established with {}", addr);
                            stream = Some(new_stream);
                            active.store(true, Ordering::Release);
                        }
                        Err(error) => {
                            debug!("Remote input to {} unavailable: {}", addr, error);
                            active.store(false, Ordering::Release);
                            retry_after = Instant::now() + REMOTE_INPUT_RETRY_DELAY;
                        }
                    }
                }
            }
            RemoteInputCommand::Events(first) => {
                let mut batch = first;
                let mut stop_after = false;

                // Small coalescing window: a 120 Hz touch stream becomes ~8
                // frames per second instead of one stream write per sample.
                tokio::time::sleep(REMOTE_INPUT_BATCH_DELAY).await;
                while batch.len() < input::MAX_INPUT_EVENTS_PER_BATCH {
                    let next = if let Some(command) = deferred.pop_front() {
                        Ok(command)
                    } else {
                        rx.try_recv()
                    };
                    match next {
                        Ok(RemoteInputCommand::Events(mut more)) => {
                            let remaining = input::MAX_INPUT_EVENTS_PER_BATCH - batch.len();
                            if more.len() <= remaining {
                                batch.extend(more);
                            } else {
                                let tail = more.split_off(remaining);
                                batch.extend(more);
                                deferred.push_front(RemoteInputCommand::Events(tail));
                                break;
                            }
                        }
                        Ok(RemoteInputCommand::Start) => {}
                        Ok(RemoteInputCommand::Stop) => {
                            stop_after = true;
                            break;
                        }
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            stop_after = true;
                            break;
                        }
                    }
                }

                if stream.is_none() {
                    if Instant::now() < retry_after {
                        if stop_after {
                            break;
                        }
                        continue;
                    }
                    match open_remote_input_stream(&transport, &key_store, addr).await {
                        Ok(new_stream) => {
                            info!("Remote-input session established with {}", addr);
                            stream = Some(new_stream);
                            active.store(true, Ordering::Release);
                            retry_after = Instant::now();
                        }
                        Err(error) => {
                            // The desktop may have remote input disabled, may be
                            // showing a portal prompt, or may be an older build
                            // that ignores stream type 4. Retry slowly rather
                            // than reconnecting for every touch sample.
                            debug!("Remote input to {} unavailable: {}", addr, error);
                            active.store(false, Ordering::Release);
                            retry_after = Instant::now() + REMOTE_INPUT_RETRY_DELAY;
                            if stop_after {
                                break;
                            }
                            continue;
                        }
                    }
                }

                if let Some((send, _)) = stream.as_mut()
                    && let Err(error) =
                        write_remote_input_frame(send, &RemoteInputMessage::Events(batch)).await
                {
                    warn!("Remote-input send to {} failed: {}", addr, error);
                    stream = None;
                    active.store(false, Ordering::Release);
                    retry_after = Instant::now() + REMOTE_INPUT_RETRY_DELAY;
                }

                if stop_after {
                    break;
                }
            }
        }
    }

    active.store(false, Ordering::Release);
    if let Some((mut send, _)) = stream {
        let _ = write_remote_input_frame(&mut send, &RemoteInputMessage::Stop).await;
        let _ = send.finish();
    }
    debug!("Remote-input sender session with {} ended", addr);
}

async fn open_remote_input_stream(
    transport: &QuicTransport,
    key_store: &RwLock<KeyStore>,
    addr: SocketAddr,
) -> Result<(quinn::SendStream, quinn::RecvStream)> {
    let (mut send, mut recv) = transport
        .open_stream(addr, QuicTransport::STREAM_TYPE_INPUT)
        .await?;

    // The transport deliberately allows unknown peers to connect for pairing.
    // Remote input is a much stronger capability, so require an established
    // trust relationship before even sending the Start frame.
    let fingerprint = transport
        .get_connection_fingerprint(addr)
        .await
        .ok_or(ConnectedError::PeerNotTrusted)?;
    if !key_store.read().is_trusted(&fingerprint) {
        let _ = send.finish();
        return Err(ConnectedError::PeerNotTrusted);
    }

    write_remote_input_frame(
        &mut send,
        &RemoteInputMessage::Start {
            version: input::INPUT_PROTOCOL_VERSION,
        },
    )
    .await?;

    let response = tokio::time::timeout(
        REMOTE_INPUT_HANDSHAKE_TIMEOUT,
        read_remote_input_frame(&mut recv),
    )
    .await
    .map_err(|_| ConnectedError::Timeout("remote-input handshake timed out".to_string()))??;

    match response {
        RemoteInputMessage::Started => Ok((send, recv)),
        RemoteInputMessage::Denied { reason } => {
            let _ = send.finish();
            Err(ConnectedError::Protocol(format!(
                "remote input denied: {reason}"
            )))
        }
        _ => {
            let _ = send.finish();
            Err(ConnectedError::Protocol(
                "unexpected remote-input handshake response".to_string(),
            ))
        }
    }
}

async fn write_remote_input_frame(
    send: &mut quinn::SendStream,
    message: &RemoteInputMessage,
) -> Result<()> {
    let frame = input::encode_frame(message)?;
    send.write_all(&frame).await?;
    Ok(())
}

async fn read_remote_input_frame(recv: &mut quinn::RecvStream) -> Result<RemoteInputMessage> {
    let mut len_buf = [0u8; 4];
    recv.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > input::MAX_INPUT_FRAME_SIZE {
        return Err(ConnectedError::Protocol(
            "remote-input frame has invalid length".to_string(),
        ));
    }
    let mut payload = vec![0u8; len];
    recv.read_exact(&mut payload).await?;
    input::decode_payload(&payload)
}

async fn deny_remote_input(send: &mut quinn::SendStream, reason: &str) {
    let _ = write_remote_input_frame(
        send,
        &RemoteInputMessage::Denied {
            reason: reason.to_string(),
        },
    )
    .await;
    let _ = send.finish();
}

#[allow(clippy::too_many_arguments)]
async fn handle_remote_input_stream(
    session_id: u64,
    addr: SocketAddr,
    fingerprint: String,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    enabled: Arc<AtomicBool>,
    key_store: Arc<RwLock<KeyStore>>,
    event_tx: broadcast::Sender<ConnectedEvent>,
    mut cancel: oneshot::Receiver<()>,
    session_slot: Arc<tokio::sync::Semaphore>,
) {
    let from_device = key_store
        .read()
        .get_peer_name(&fingerprint)
        .unwrap_or_else(|| "Unknown device".to_string());

    let handshake = tokio::select! {
        _ = &mut cancel => return,
        result = tokio::time::timeout(
            REMOTE_INPUT_HANDSHAKE_TIMEOUT,
            read_remote_input_frame(&mut recv),
        ) => result,
    };

    let version = match handshake {
        Ok(Ok(RemoteInputMessage::Start { version })) => version,
        Ok(Ok(_)) => {
            deny_remote_input(&mut send, "expected input handshake").await;
            return;
        }
        Ok(Err(error)) => {
            debug!("Remote-input handshake from {} failed: {}", addr, error);
            return;
        }
        Err(_) => {
            deny_remote_input(&mut send, "input handshake timed out").await;
            return;
        }
    };

    if version != input::INPUT_PROTOCOL_VERSION {
        deny_remote_input(&mut send, "unsupported input protocol version").await;
        warn!(
            "Rejected remote input from {}: protocol version {} (expected {})",
            addr,
            version,
            input::INPUT_PROTOCOL_VERSION
        );
        return;
    }

    if !key_store.read().is_trusted(&fingerprint) {
        deny_remote_input(&mut send, "remote input requires a trusted device").await;
        debug!(
            "Denied remote input from {}: peer is no longer trusted",
            addr
        );
        return;
    }

    if !enabled.load(Ordering::Relaxed) {
        deny_remote_input(&mut send, "remote input is disabled on this device").await;
        debug!("Denied remote input from {}: disabled in settings", addr);
        return;
    }

    // Only one phone may inject at a time. Keep the permit for the whole
    // handshake and event loop so a second stream cannot become active while
    // the first still owns the desktop. Same-peer replacements are serialized
    // by the dispatcher, which cancels and joins the old handler first.
    let _session_permit = match session_slot.try_acquire_owned() {
        Ok(permit) => permit,
        Err(_) => {
            deny_remote_input(&mut send, &RemoteInputError::AlreadyActive.to_string()).await;
            debug!(
                "Denied remote input from {}: another session is active",
                addr
            );
            return;
        }
    };

    if let Err(error) = write_remote_input_frame(&mut send, &RemoteInputMessage::Started).await {
        debug!("Failed to confirm remote input to {}: {}", addr, error);
        return;
    }

    info!("Remote-input session started from {}", from_device);
    let _ = event_tx.send(ConnectedEvent::RemoteInputSessionStarted {
        session_id,
        from_device: from_device.clone(),
    });

    loop {
        let frame = tokio::select! {
            _ = &mut cancel => break,
            result = read_remote_input_frame(&mut recv) => result,
        };

        match frame {
            Ok(RemoteInputMessage::Events(events)) => {
                if !enabled.load(Ordering::Relaxed) {
                    deny_remote_input(&mut send, "remote input was disabled").await;
                    break;
                }
                if !key_store.read().is_trusted(&fingerprint) {
                    deny_remote_input(&mut send, "remote input trust was revoked").await;
                    break;
                }
                if let Err(reason) = input::validate_events(&events) {
                    // Never include event payloads (which may contain text) in logs.
                    warn!("Invalid remote-input batch from {}: {}", addr, reason);
                    deny_remote_input(&mut send, "invalid input event").await;
                    break;
                }
                let _ = event_tx.send(ConnectedEvent::RemoteInput {
                    session_id,
                    from_device: from_device.clone(),
                    events,
                });
            }
            Ok(RemoteInputMessage::Stop) => break,
            Ok(RemoteInputMessage::Start { .. }) => {
                warn!("Duplicate remote-input handshake from {}", addr);
                break;
            }
            Ok(RemoteInputMessage::Started | RemoteInputMessage::Denied { .. }) => {
                warn!("Unexpected remote-input control frame from {}", addr);
                break;
            }
            Err(error) => {
                debug!("Remote-input stream from {} ended: {}", addr, error);
                break;
            }
        }
    }

    let _ = event_tx.send(ConnectedEvent::RemoteInputSessionEnded {
        session_id,
        from_device,
    });
    debug!("Remote-input receiver session with {} ended", addr);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending_map() -> Arc<RwLock<PendingPairingRequestMap>> {
        Arc::new(RwLock::new(HashMap::new()))
    }

    fn test_addr(port: u16) -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)), port)
    }

    /// An impostor claiming an already-pending device_id must not displace the
    /// legitimate request: both stay pending, each keyed by its own (authenticated
    /// from the TLS handshake) fingerprint.
    #[test]
    fn same_device_id_claim_does_not_displace_pending_request() {
        let pending = pending_map();
        let legit_fp = "aa".repeat(32);
        let attacker_fp = "bb".repeat(32);

        record_pending_pairing_request(
            &pending,
            "victim-device-id".to_string(),
            legit_fp.clone(),
            test_addr(1),
            0,
        );
        record_pending_pairing_request(
            &pending,
            "victim-device-id".to_string(),
            attacker_fp.clone(),
            test_addr(2),
            0,
        );

        assert!(has_pending_pairing_request(&pending, &legit_fp));
        assert!(has_pending_pairing_request(&pending, &attacker_fp));
    }

    /// Approving the legitimate device clears only the legitimate fingerprint;
    /// the impostor's request is still pending (and vice versa).
    #[test]
    fn clear_by_fingerprint_removes_only_that_fingerprint() {
        let pending = pending_map();
        let legit_fp = "aa".repeat(32);
        let attacker_fp = "bb".repeat(32);
        record_pending_pairing_request(
            &pending,
            "id".to_string(),
            legit_fp.clone(),
            test_addr(1),
            0,
        );
        record_pending_pairing_request(
            &pending,
            "id".to_string(),
            attacker_fp.clone(),
            test_addr(2),
            0,
        );

        let handshakes: Arc<RwLock<PendingHandshakeMap>> = Arc::new(RwLock::new(HashMap::new()));
        clear_pending_pairing_state(&handshakes, &pending, None, Some(&legit_fp), None);

        assert!(!has_pending_pairing_request(&pending, &legit_fp));
        assert!(has_pending_pairing_request(&pending, &attacker_fp));
    }

    /// A locally-initiated cancel (end_pairing) clears by claimed device_id —
    /// the id the user saw — regardless of fingerprints, since it expresses
    /// local intent for the device the user selected.
    #[test]
    fn local_cancel_clears_all_claims_for_device_id() {
        let pending = pending_map();
        let fp_a = "aa".repeat(32);
        let fp_b = "bb".repeat(32);
        record_pending_pairing_request(
            &pending,
            "device-x".to_string(),
            fp_a.clone(),
            test_addr(1),
            0,
        );
        record_pending_pairing_request(
            &pending,
            "device-y".to_string(),
            fp_b.clone(),
            test_addr(2),
            0,
        );

        let handshakes: Arc<RwLock<PendingHandshakeMap>> = Arc::new(RwLock::new(HashMap::new()));
        clear_pending_pairing_state(&handshakes, &pending, Some("device-x"), None, None);

        assert!(!has_pending_pairing_request(&pending, &fp_a));
        assert!(has_pending_pairing_request(&pending, &fp_b));
    }

    /// Requests expire after PENDING_PAIRING_REQUEST_TTL and no longer
    /// authorize trust.
    #[test]
    fn expired_pending_request_is_not_active() {
        let pending = pending_map();
        let fp = "cc".repeat(32);
        pending.write().insert(
            fp.clone(),
            PendingPairingRequest {
                created_at: Instant::now()
                    .checked_sub(PENDING_PAIRING_REQUEST_TTL + Duration::from_secs(1))
                    .expect("instant subtraction"),
                device_id: "device".to_string(),
                addr: test_addr(1),
                listening_port: 0,
            },
        );

        assert!(!has_pending_pairing_request(&pending, &fp));
    }

    /// Re-recording the same fingerprint refreshes its timestamp instead of
    /// duplicating the entry.
    #[test]
    fn re_record_refreshes_single_entry() {
        let pending = pending_map();
        let fp = "dd".repeat(32);
        record_pending_pairing_request(&pending, "old-id".to_string(), fp.clone(), test_addr(1), 0);
        // Force the first record to look old, then refresh it.
        {
            let mut map = pending.write();
            let entry = map.get_mut(&fp).expect("entry present");
            entry.created_at = Instant::now()
                .checked_sub(PENDING_PAIRING_REQUEST_TTL - Duration::from_secs(5))
                .expect("instant subtraction");
        }
        record_pending_pairing_request(&pending, "new-id".to_string(), fp.clone(), test_addr(2), 0);

        let map = pending.read();
        assert_eq!(map.len(), 1);
        let entry = map.get(&fp).expect("entry present");
        assert_eq!(entry.device_id, "new-id");
        assert!(entry.created_at.elapsed() < PENDING_PAIRING_REQUEST_TTL);
    }
}
