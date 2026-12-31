use crate::error::{ConnectedError, Result};
use crate::security::KeyStore;
use crate::telephony::TelephonyMessage;
use parking_lot::RwLock;
use quinn::{
    ClientConfig, Connection, Endpoint, RecvStream, SendStream, ServerConfig, TransportConfig,
    VarInt,
};

use rustls::DistinguishedName;
use rustls::pki_types::CertificateDer;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};

const ALPN_PROTOCOL: &[u8] = b"connected/1";
const PING_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
// Allows large RCS/MMS payloads (photos/videos) to pass through the telephony
// channel without being dropped by the transport size gate.
pub const MAX_MESSAGE_SIZE: usize = 105 * 1024 * 1024;

/// M7: Maximum concurrent connections allowed from a single IP address.
const MAX_CONNECTIONS_PER_IP: usize = 10;
/// M7: Maximum total concurrent connections the server will accept.
const MAX_TOTAL_CONNECTIONS: usize = 200;

// LAN-optimized transport parameters for WiFi 5/6 (802.11ac/ax)
// These values are tuned for 2.4GHz and 5GHz WiFi with typical RTT of 5-20ms
const INITIAL_RTT_MS: u64 = 5; // Lower initial RTT for faster startup on LAN
const MAX_IDLE_TIMEOUT_SECS: u64 = 20;
const KEEP_ALIVE_INTERVAL_SECS: u64 = 15;
const MAX_CONCURRENT_BIDI_STREAMS: u32 = 256; // Increased for better parallelism
const MAX_CONCURRENT_UNI_STREAMS: u32 = 256; // Increased for better parallelism
const MAX_IN_FLIGHT_STREAM_HANDLERS: usize = 32;
const STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for reading a complete control-stream message body. The
/// per-connection stream handler permits are held while the body arrives, so
/// without this bound a peer can slowloris all `MAX_IN_FLIGHT_STREAM_HANDLERS`
/// slots by sending a length prefix and then stalling, blocking every
/// subsequent stream on that connection. 120 s bounds even a maximum-size
/// (105 MB) telephony frame to a ~7 Mbit/s floor, far below LAN throughput.
const CONTROL_MESSAGE_TIMEOUT: Duration = Duration::from_secs(120);
const STREAM_RECEIVE_WINDOW: u32 = 64 * 1024 * 1024; // 64MB per stream
const CONNECTION_RECEIVE_WINDOW: u32 = 256 * 1024 * 1024; // 256MB per connection
const SEND_WINDOW: u64 = 128 * 1024 * 1024; // 128MB send window for high-speed LAN

fn default_protocol_version() -> u32 {
    crate::MIN_COMPATIBLE_PROTOCOL_VERSION
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Message {
    Ping {
        from_id: String,
        timestamp: u64,
    },
    Pong {
        from_id: String,
        timestamp: u64,
    },
    Handshake {
        device_id: String,
        device_name: String,
        listening_port: u16,
        #[serde(default = "default_protocol_version")]
        protocol_version: u32,
    },
    HandshakeAck {
        device_id: String,
        device_name: String,
        #[serde(default = "default_protocol_version")]
        protocol_version: u32,
    },
    HandshakeReject {
        device_id: String,
        reason: Option<String>,
    },
    Clipboard {
        text: String,
    },
    FileTransfer,
    /// Sent when a device unpairs/blocks another device
    DeviceUnpaired {
        device_id: String,
    },
    MediaControl(MediaControlMessage),
    /// Telephony messages (SMS, calls, contacts)
    Telephony(TelephonyMessage),
    /// Remote power/session commands (shutdown, restart, sign out)
    RemoteCommand(RemoteCommandMessage),
    /// Lightweight keepalive/warm message between already-paired peers.
    /// Unlike [`Message::Handshake`] it carries zero pairing semantics: the
    /// receiver never emits pairing UI events, never auto-trusts, and never
    /// acks. Its only purpose is to let the receiver register a connection
    /// alias (sender's listen address → this inbound connection) so future
    /// sends reuse the existing connection instead of dialing a new one —
    /// which is what default-deny host firewalls block. Receivers register
    /// the alias for any non-blocked sender (including not-yet-paired peers,
    /// whose pairing handshake can then ride back over the reverse path);
    /// strict sends still re-verify trust before reusing any alias, so a
    /// Hello can never elevate trust (see
    /// `ConnectedClient::ensure_peer_connection`).
    ///
    /// Wire-safety: this MUST stay the last variant. Postcard encodes the
    /// variant index, so old peers reject an unknown trailing index with a
    /// clean decode error (message dropped, harmless). Inserting anything
    /// after it — or reordering — could make old peers misparse a Hello as
    /// an actionable message. Pinned by
    /// `tests::hello_stays_the_last_message_variant`.
    Hello {
        device_id: String,
        device_name: String,
        listening_port: u16,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MediaControlMessage {
    Command(MediaCommand),
    StateUpdate(MediaState),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MediaCommand {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    Stop,
    VolumeUp,
    VolumeDown,
    Mute,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MediaState {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub playing: bool,
}

/// Remote power/session commands sent between desktop peers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RemoteCommandMessage {
    Command(RemoteCommand),
}

/// A single remote command that can be executed on a trusted peer's machine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum RemoteCommand {
    /// Power off the machine.
    Shutdown,
    /// Reboot the machine.
    Restart,
    /// End the current user session (log out).
    SignOut,
    /// Open a URL (e.g. YouTube video or web page) on the remote machine.
    OpenUrl(String),
}

struct ConnectionCache {
    connections: HashMap<SocketAddr, CachedConnection>,
}

struct CachedConnection {
    connection: Connection,
    last_used: std::time::Instant,
}

/// An accepted remote-input stream. The semaphore permit is held for the
/// lifetime of the client-side input session so a peer cannot exhaust the
/// per-connection stream-handler budget with idle input streams.
pub type InputStreamItem = (
    SocketAddr,
    String,
    SendStream,
    RecvStream,
    tokio::sync::OwnedSemaphorePermit,
);

#[derive(Clone)]
struct TransportHandlers {
    message_tx: mpsc::Sender<(SocketAddr, String, Message, Option<SendStream>)>,
    file_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
    fs_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
    input_stream_tx: mpsc::Sender<InputStreamItem>,
    node_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
}

impl ConnectionCache {
    fn new() -> Self {
        Self {
            connections: HashMap::new(),
        }
    }

    fn canonicalize_addr(addr: &SocketAddr) -> SocketAddr {
        match addr.ip() {
            std::net::IpAddr::V6(v6) => {
                // Only map IPv4-mapped addresses (::ffff:x.x.x.x), NOT deprecated
                // IPv4-compatible addresses (::x.x.x.x). `to_ipv4()` maps both,
                // which could cause two distinct IPv6 peers to collide in the cache.
                if let Some(v4) = v6.to_ipv4_mapped() {
                    SocketAddr::new(std::net::IpAddr::V4(v4), addr.port())
                } else {
                    *addr
                }
            }
            _ => *addr,
        }
    }

    fn get(&mut self, addr: &SocketAddr) -> Option<Connection> {
        let key = Self::canonicalize_addr(addr);
        if let Some(cached) = self.connections.get_mut(&key) {
            if cached.connection.close_reason().is_none() {
                cached.last_used = std::time::Instant::now();
                return Some(cached.connection.clone());
            } else {
                self.connections.remove(&key);
            }
        }
        None
    }

    fn insert(&mut self, addr: SocketAddr, connection: Connection) {
        let key = Self::canonicalize_addr(&addr);
        let now = std::time::Instant::now();
        // Same fix as cleanup_stale_connections: avoid evicting everything on
        // fresh boot when checked_sub underflows.
        let cutoff = now.checked_sub(Duration::from_secs(300));
        self.connections.retain(|_, v| {
            if v.connection.close_reason().is_some() {
                return false;
            }
            if let Some(c) = cutoff {
                return v.last_used > c;
            }
            true
        });

        self.connections.insert(
            key,
            CachedConnection {
                connection,
                last_used: now,
            },
        );
    }

    fn register_alias(&mut self, original_addr: SocketAddr, alias_addr: SocketAddr) {
        let key = Self::canonicalize_addr(&original_addr);
        if let Some(cached) = self.connections.get(&key) {
            let conn = cached.connection.clone();
            let alias_key = Self::canonicalize_addr(&alias_addr);

            // Security: before clobbering an existing connection at the alias
            // address, verify the TLS fingerprints match.  A malicious peer
            // could claim any listening_port in its Handshake; without this
            // check it could hijack another peer's cached connection slot.
            if let Some(existing) = self.connections.get(&alias_key)
                && existing.connection.stable_id() != conn.stable_id()
                && existing.connection.close_reason().is_none()
            {
                let existing_fp = QuicTransport::get_peer_fingerprint(&existing.connection);
                let new_fp = QuicTransport::get_peer_fingerprint(&conn);

                match (&existing_fp, &new_fp) {
                    (Some(efp), Some(nfp)) if efp == nfp => {
                        // Both fingerprints known and identical — safe to replace.
                        info!(
                            "Closing existing connection at alias {} (replaced by alias from {}, same fingerprint)",
                            alias_addr, original_addr
                        );
                        existing
                            .connection
                            .close(VarInt::from_u32(0), b"replaced by alias");
                    }
                    (Some(efp), Some(nfp)) => {
                        // Both known but different — reject to prevent hijack.
                        warn!(
                            "Refusing alias {} -> {}: existing connection has different \
                             fingerprint ({} vs {}). Possible hijack attempt.",
                            alias_addr, original_addr, efp, nfp
                        );
                        return;
                    }
                    _ => {
                        // One or both fingerprints unknown — refuse replacement to
                        // prevent a malicious peer from hijacking a legitimate
                        // connection slot by claiming an arbitrary listening_port.
                        warn!(
                            "Refusing alias {} -> {}: cannot verify fingerprints \
                             (existing: {:?}, new: {:?}). Refusing replacement for safety.",
                            alias_addr, original_addr, existing_fp, new_fp
                        );
                        return;
                    }
                }
            }

            self.connections.insert(
                alias_key,
                CachedConnection {
                    connection: conn,
                    last_used: std::time::Instant::now(),
                },
            );
            debug!("Aliased connection {} -> {}", alias_addr, original_addr);
        } else {
            warn!(
                "Could not alias {} -> {}: original not found",
                alias_addr, original_addr
            );
        }
    }

    fn remove(&mut self, addr: &SocketAddr) -> Option<Connection> {
        let key = Self::canonicalize_addr(addr);
        self.connections.remove(&key).map(|c| c.connection)
    }
}

/// RAII guard that removes an address from the `connecting` set on drop.
/// Used to prevent TOCTOU races in `connect` / `connect_allow_unknown`.
struct ConnectingGuard {
    connecting: Arc<tokio::sync::Mutex<HashSet<SocketAddr>>>,
    addr: SocketAddr,
}

impl Drop for ConnectingGuard {
    fn drop(&mut self) {
        // Try the fast, non-blocking path first.
        if let Ok(mut set) = self.connecting.try_lock() {
            set.remove(&self.addr);
        } else {
            // Lock is contended — try to spawn a background task to guarantee cleanup.
            // If the Tokio runtime is already shut down (e.g. during shutdown), spawning
            // would panic — in that case the process is exiting anyway so the leak is harmless.
            let connecting = self.connecting.clone();
            let addr = self.addr;
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    connecting.lock().await.remove(&addr);
                });
            } else {
                tracing::debug!(
                    "ConnectingGuard: runtime gone, leaking connecting entry for {} (shutdown)",
                    addr
                );
            }
        }
    }
}

pub struct QuicTransport {
    endpoint: Endpoint,
    /// WiFi Aware (NAN) endpoints for IPv6 link-local connections, keyed by
    /// the peer's link-local address. Each peer gets its own endpoint so a
    /// new NAN data path (e.g. a third device nearby) replaces only that
    /// peer's endpoint instead of tearing down links to other peers.
    aware_endpoints: RwLock<HashMap<Option<Ipv6Addr>, Endpoint>>,
    aware_scopes: RwLock<HashMap<Ipv6Addr, u32>>,
    local_id: String,
    client_config: ClientConfig,
    client_config_allow_unknown: ClientConfig,
    connection_cache: Arc<RwLock<ConnectionCache>>,
    handlers: Arc<RwLock<Option<TransportHandlers>>>,
    key_store: Arc<RwLock<KeyStore>>,
    /// Tracks addresses with an in-progress outbound connection attempt.
    /// Prevents the TOCTOU race where two tasks both miss the cache and
    /// create duplicate connections to the same address concurrently.
    connecting: Arc<tokio::sync::Mutex<HashSet<SocketAddr>>>,
}

impl QuicTransport {
    /// Application-close reason reserved for *genuine* unpair flows.
    /// The remote side interprets a connection closed with this exact reason
    /// as "the peer unpaired me", so it must NEVER be used for routine
    /// invalidations (stale connections, retries, ping failures) — doing so
    /// would silently destroy pairing state on both sides.
    pub const CLOSE_REASON_UNPAIRED: &'static [u8] = b"unpaired";
    /// Application-close reason for routine connection invalidation (retries,
    /// stale cache entries, transient failures). Deliberately distinct from
    /// [`Self::CLOSE_REASON_UNPAIRED`] so the remote does not treat it as an
    /// unpair signal.
    pub const CLOSE_REASON_STALE: &'static [u8] = b"stale";
    /// Application-close reason used when we actively reject a pairing attempt.
    pub const CLOSE_REASON_REJECTED: &'static [u8] = b"pairing-rejected";

    /// Bind a UDP socket, falling back to nearby ports when the requested one
    /// is taken. Without this, callers that request the stable
    /// [`crate::DEFAULT_QUIC_PORT`] would fail to start whenever a stale
    /// instance (or anything else) still holds the port, and callers that
    /// request port 0 get an ephemeral port as before. Tries the requested
    /// port, then the next [`crate::PORT_FALLBACK_ATTEMPTS`] ports, then 0.
    /// The caller must read back the actual port (`local_addr`) — it is
    /// advertised via mDNS, so peers follow it automatically. Firewall rules
    /// should target the stable default port; a fallback is logged as a
    /// warning because the firewall rule will not cover it.
    fn bind_udp_socket(bind_addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
        fn bind_once(addr: SocketAddr) -> std::io::Result<std::net::UdpSocket> {
            let domain = if addr.is_ipv4() {
                Domain::IPV4
            } else {
                Domain::IPV6
            };
            let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
            socket.set_reuse_address(true)?;
            #[cfg(unix)]
            {
                let _ = socket.set_reuse_port(true);
            }
            let _ = socket.set_send_buffer_size(8 * 1024 * 1024);
            let _ = socket.set_recv_buffer_size(8 * 1024 * 1024);
            socket.bind(&SockAddr::from(addr))?;
            Ok(socket.into())
        }

        if bind_addr.port() == 0 {
            return bind_once(bind_addr);
        }
        let mut candidates = vec![bind_addr.port()];
        for i in 1..=crate::PORT_FALLBACK_ATTEMPTS {
            candidates.push(bind_addr.port().saturating_add(i));
        }
        candidates.push(0);
        let mut last_err = None;
        for port in candidates {
            let addr = SocketAddr::new(bind_addr.ip(), port);
            match bind_once(addr) {
                Ok(sock) => {
                    if port != bind_addr.port() {
                        tracing::warn!(
                            "UDP port {} in use, bound {} instead — update firewall rules if peers cannot connect",
                            bind_addr.port(),
                            sock.local_addr().map(|a| a.port()).unwrap_or(port)
                        );
                    }
                    return Ok(sock);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::AddrInUse, "no UDP port available")
        }))
    }

    pub async fn new(
        bind_addr: SocketAddr,
        local_id: String,
        key_store: Arc<RwLock<KeyStore>>,
    ) -> Result<Self> {
        let (server_config, _) = Self::create_server_config(&key_store)?;
        let client_config = Self::create_client_config(&key_store, false)?;
        let client_config_allow_unknown = Self::create_client_config(&key_store, true)?;

        #[cfg(not(target_os = "ios"))]
        let mut endpoint = {
            let socket = Self::bind_udp_socket(bind_addr)?;
            Endpoint::new(
                quinn::EndpointConfig::default(),
                Some(server_config),
                socket,
                Arc::new(quinn::TokioRuntime),
            )?
        };

        #[cfg(target_os = "ios")]
        let mut endpoint = {
            let start = std::time::Instant::now();
            let max_wait = std::time::Duration::from_secs(30);
            let mut delay = std::time::Duration::from_millis(500);
            loop {
                match Self::bind_udp_socket(bind_addr) {
                    Ok(socket) => {
                        match Endpoint::new(
                            quinn::EndpointConfig::default(),
                            Some(server_config.clone()),
                            socket,
                            Arc::new(quinn::TokioRuntime),
                        ) {
                            Ok(ep) => break ep,
                            Err(e) => {
                                return Err(ConnectedError::Io(e));
                            }
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::PermissionDenied
                            && start.elapsed() < max_wait =>
                    {
                        // iOS Local Network permission not yet granted.
                        // The system shows the permission dialog asynchronously
                        // when it detects the first UDP bind attempt.  Retry
                        // with exponential backoff so we succeed as soon as the
                        // user taps "Allow".
                        tokio::time::sleep(delay).await;
                        delay = std::cmp::min(delay * 2, std::time::Duration::from_secs(4));
                        continue;
                    }
                    Err(e) => {
                        return Err(ConnectedError::Io(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            format!(
                                "Failed to bind QUIC socket on iOS. \
                                 Grant Local Network permission in Settings, \
                                 or restart the app and accept the permission prompt. \
                                 Underlying error: {}",
                                e
                            ),
                        )));
                    }
                }
            }
        };
        endpoint.set_default_client_config(client_config.clone());

        info!("QUIC transport listening on {}", bind_addr);

        Ok(Self {
            endpoint,
            aware_endpoints: RwLock::new(HashMap::new()),
            aware_scopes: RwLock::new(HashMap::new()),
            local_id,
            client_config,
            client_config_allow_unknown,
            connection_cache: Arc::new(RwLock::new(ConnectionCache::new())),
            handlers: Arc::new(RwLock::new(None)),
            key_store: key_store.clone(),
            connecting: Arc::new(tokio::sync::Mutex::new(HashSet::new())),
        })
    }

    /// Set the WiFi Aware endpoint for IPv6 link-local connections.
    /// This endpoint is used when connecting to fe80:: addresses from NAN.
    pub fn set_aware_endpoint(
        &self,
        socket: std::net::UdpSocket,
        peer_ipv6: Option<Ipv6Addr>,
        peer_scope_id: u32,
    ) -> Result<()> {
        if let Some(peer_ipv6) = peer_ipv6
            && peer_scope_id != 0
        {
            self.aware_scopes.write().insert(peer_ipv6, peer_scope_id);
            debug!(
                "Registered WiFi Aware scope {} for peer {}",
                peer_scope_id, peer_ipv6
            );
        }

        let (server_config, _) = Self::create_server_config(&self.key_store)?;
        let mut endpoint = Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server_config),
            socket,
            Arc::new(quinn::TokioRuntime),
        )?;
        endpoint.set_default_client_config(self.client_config.clone());
        info!("WiFi Aware endpoint created");
        if let Some(old_endpoint) = self
            .aware_endpoints
            .write()
            .insert(peer_ipv6, endpoint.clone())
        {
            old_endpoint.close(VarInt::from_u32(0), b"aware-replaced");
        }
        self.spawn_aware_accept_loop(endpoint);
        Ok(())
    }

    fn scoped_addr_for_aware(&self, addr: SocketAddr) -> SocketAddr {
        let SocketAddr::V6(v6) = addr else {
            return addr;
        };
        if !v6.ip().is_unicast_link_local() || v6.scope_id() != 0 {
            return SocketAddr::V6(v6);
        }

        let Some(scope_id) = self.aware_scopes.read().get(v6.ip()).copied() else {
            return SocketAddr::V6(v6);
        };

        let scoped = SocketAddr::V6(SocketAddrV6::new(
            *v6.ip(),
            v6.port(),
            v6.flowinfo(),
            scope_id,
        ));
        debug!(
            "Scoped WiFi Aware link-local address {} -> {}",
            addr, scoped
        );
        scoped
    }

    fn spawn_aware_accept_loop(&self, endpoint: Endpoint) {
        let handlers = { self.handlers.read().clone() };
        let Some(handlers) = handlers else {
            debug!("WiFi Aware endpoint registered before transport handlers; listener deferred");
            return;
        };

        let local_id = self.local_id.clone();
        let connection_cache = self.connection_cache.clone();
        let key_store = self.key_store.clone();
        tokio::spawn(async move {
            info!("WiFi Aware QUIC server started, waiting for connections");
            Self::accept_loop(
                endpoint,
                handlers.message_tx,
                handlers.file_stream_tx,
                handlers.fs_stream_tx,
                handlers.input_stream_tx,
                handlers.node_stream_tx,
                local_id,
                connection_cache,
                key_store,
            )
            .await;
        });
    }

    /// Check if an address is an IPv6 link-local address (WiFi Aware).
    fn is_link_local(addr: &SocketAddr) -> bool {
        match addr.ip() {
            std::net::IpAddr::V6(v6) => v6.is_unicast_link_local(),
            _ => false,
        }
    }

    /// Get the appropriate endpoint for a given address.
    /// Returns the peer's WiFi Aware endpoint for IPv6 link-local addresses,
    /// and the main endpoint otherwise.
    fn get_endpoint_for_addr(&self, addr: &SocketAddr) -> Endpoint {
        if Self::is_link_local(addr) {
            let endpoints = self.aware_endpoints.read();
            let keys: Vec<Ipv6Addr> = endpoints.keys().flatten().copied().collect();
            let endpoint = Self::select_aware_key(addr, &keys)
                .and_then(|key| endpoints.get(&Some(key)).cloned())
                .or_else(|| {
                    // No exact match (e.g. the peer address changed between
                    // injection and dial): a single registered endpoint is
                    // unambiguous, anything else must not guess.
                    if endpoints.len() == 1 {
                        endpoints.values().next().cloned()
                    } else {
                        None
                    }
                });
            if let Some(endpoint) = endpoint {
                return endpoint;
            }
            warn!(
                "IPv6 link-local address but no matching WiFi Aware endpoint configured, falling back to main endpoint"
            );
        }
        self.endpoint.clone()
    }

    /// Selects the WiFi Aware endpoint key to use for a dial target. An exact
    /// peer match wins; a single registered endpoint is an unambiguous
    /// fallback; otherwise no aware endpoint applies (a multi-peer dial with
    /// no match must not send traffic out on the wrong NAN link).
    fn select_aware_key(addr: &SocketAddr, keys: &[Ipv6Addr]) -> Option<Ipv6Addr> {
        let SocketAddr::V6(v6) = addr else {
            return None;
        };
        if !v6.ip().is_unicast_link_local() {
            return None;
        }
        if keys.contains(v6.ip()) {
            return Some(*v6.ip());
        }
        if keys.len() == 1 {
            return Some(keys[0]);
        }
        None
    }

    /// Shared accept loop for both main and WiFi Aware endpoints.
    #[allow(clippy::too_many_arguments)]
    async fn accept_loop(
        endpoint: Endpoint,
        message_tx: mpsc::Sender<(SocketAddr, String, Message, Option<SendStream>)>,
        file_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        fs_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        input_stream_tx: mpsc::Sender<InputStreamItem>,
        node_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        local_id: String,
        connection_cache: Arc<RwLock<ConnectionCache>>,
        key_store: Arc<RwLock<KeyStore>>,
    ) {
        // M7: Per-IP connection counts for rate-limiting
        let ip_connection_counts: Arc<RwLock<std::collections::HashMap<IpAddr, usize>>> =
            Arc::new(RwLock::new(std::collections::HashMap::new()));
        let total_connections: Arc<std::sync::atomic::AtomicUsize> =
            Arc::new(std::sync::atomic::AtomicUsize::new(0));

        while let Some(incoming) = endpoint.accept().await {
            let remote_ip = incoming.remote_address().ip();

            // M7: Enforce global connection cap
            let current_total = total_connections.load(std::sync::atomic::Ordering::Relaxed);
            if current_total >= MAX_TOTAL_CONNECTIONS {
                warn!(
                    "Global connection limit reached ({}), rejecting connection from {}",
                    current_total, remote_ip
                );
                incoming.refuse();
                continue;
            }

            // M7: Enforce per-IP connection limit
            {
                let counts = ip_connection_counts.read();
                if let Some(&count) = counts.get(&remote_ip)
                    && count >= MAX_CONNECTIONS_PER_IP
                {
                    warn!(
                        "Per-IP connection limit reached ({}) for {}, rejecting",
                        count, remote_ip
                    );
                    incoming.refuse();
                    continue;
                }
            }

            // Increment counters
            {
                let mut counts = ip_connection_counts.write();
                *counts.entry(remote_ip).or_insert(0) += 1;
            }
            total_connections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

            let tx = message_tx.clone();
            let f_tx = file_stream_tx.clone();
            let fs_tx = fs_stream_tx.clone();
            let input_tx = input_stream_tx.clone();
            let node_tx = node_stream_tx.clone();
            let id = local_id.clone();
            let cache = connection_cache.clone();
            let ks = key_store.clone();
            let ip_counts = ip_connection_counts.clone();
            let total_conns = total_connections.clone();

            tokio::spawn(async move {
                // Manual drop guard to decrement counters when this task finishes
                struct ConnectionGuard {
                    ip: IpAddr,
                    ip_counts: Arc<RwLock<std::collections::HashMap<IpAddr, usize>>>,
                    total: Arc<std::sync::atomic::AtomicUsize>,
                }
                impl Drop for ConnectionGuard {
                    fn drop(&mut self) {
                        {
                            let mut counts = self.ip_counts.write();
                            if let Some(count) = counts.get_mut(&self.ip) {
                                *count = count.saturating_sub(1);
                                if *count == 0 {
                                    counts.remove(&self.ip);
                                }
                            }
                        }
                        self.total
                            .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                let _guard = ConnectionGuard {
                    ip: remote_ip,
                    ip_counts,
                    total: total_conns,
                };

                match incoming.accept() {
                    Ok(connecting) => match connecting.await {
                        Ok(connection) => {
                            let remote_addr = connection.remote_address();

                            debug!(
                                "Accepted connection from {} (RTT: {:?})",
                                remote_addr,
                                connection.rtt()
                            );

                            // Cache the incoming connection so we can reuse it for outgoing requests
                            {
                                let mut c = cache.write();
                                c.insert(remote_addr, connection.clone());
                            }

                            if let Err(e) = Self::handle_connection(
                                connection,
                                remote_addr,
                                tx,
                                f_tx,
                                fs_tx,
                                input_tx,
                                node_tx,
                                id,
                                ks,
                            )
                            .await
                            {
                                warn!("Connection handler error: {}", e);
                            }
                        }

                        Err(e) => {
                            warn!("Failed to complete connection: {}", e);
                        }
                    },

                    Err(e) => {
                        warn!("Failed to accept connection: {}", e);
                    }
                }
            });
        }
    }

    fn spawn_connection_handler(&self, connection: Connection, remote_addr: SocketAddr) {
        let handlers = { self.handlers.read().clone() };

        let Some(handlers) = handlers else {
            debug!(
                "No transport handlers registered; skipping connection handler for {}",
                remote_addr
            );
            return;
        };

        let local_id = self.local_id.clone();
        let key_store = self.key_store.clone();

        tokio::spawn(async move {
            if let Err(e) = Self::handle_connection(
                connection,
                remote_addr,
                handlers.message_tx,
                handlers.file_stream_tx,
                handlers.fs_stream_tx,
                handlers.input_stream_tx,
                handlers.node_stream_tx,
                local_id,
                key_store,
            )
            .await
            {
                warn!("Connection handler error: {}", e);
            }
        });
    }

    fn create_transport_config() -> TransportConfig {
        let mut transport = TransportConfig::default();
        transport.initial_rtt(Duration::from_millis(INITIAL_RTT_MS));
        transport.max_idle_timeout(Some(
            VarInt::from_u32((MAX_IDLE_TIMEOUT_SECS * 1000) as u32).into(),
        ));
        transport.keep_alive_interval(Some(Duration::from_secs(KEEP_ALIVE_INTERVAL_SECS)));
        transport.max_concurrent_bidi_streams(VarInt::from_u32(MAX_CONCURRENT_BIDI_STREAMS));
        transport.max_concurrent_uni_streams(VarInt::from_u32(MAX_CONCURRENT_UNI_STREAMS));
        transport.stream_receive_window(VarInt::from_u32(STREAM_RECEIVE_WINDOW));
        transport.receive_window(VarInt::from_u32(CONNECTION_RECEIVE_WINDOW));
        transport.send_window(SEND_WINDOW);
        transport.datagram_receive_buffer_size(None);
        transport.ack_frequency_config(None);
        transport.initial_mtu(1450);
        transport.min_mtu(1200);
        transport.mtu_discovery_config(Some(Default::default()));

        // Use BBR congestion control for better throughput on high-bandwidth links
        // BBR is more efficient than NewReno for LAN transfers with large files
        transport.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));

        transport
    }

    fn create_server_config(
        key_store: &Arc<RwLock<KeyStore>>,
    ) -> Result<(ServerConfig, CertificateDer<'static>)> {
        let ks = key_store.read();
        let cert = ks.get_cert();
        let key = ks.get_key();

        let client_verifier = Arc::new(ClientVerifier {
            key_store: key_store.clone(),
        });

        let mut server_crypto = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(client_verifier)
        .with_single_cert(vec![cert.clone()], key.into())?;

        server_crypto.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
        // Security: Disable TLS 0-RTT early data to prevent replay attacks.
        // Early data is not authenticated against replay — an attacker who captures
        // a 0-RTT flight can re-send it to replay actions (file requests, clipboard
        // pushes, telephony commands, etc.). Until all 0-RTT-eligible message types
        // are proven idempotent, keep this disabled.
        server_crypto.max_early_data_size = 0;

        let mut server_config = ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)
                .map_err(|e| ConnectedError::Tls(rustls::Error::General(e.to_string())))?,
        ));

        server_config.transport_config(Arc::new(Self::create_transport_config()));

        Ok((server_config, cert))
    }

    fn create_client_config(
        key_store: &Arc<RwLock<KeyStore>>,
        allow_unknown: bool,
    ) -> Result<ClientConfig> {
        let ks = key_store.read();
        let cert = ks.get_cert();
        let key = ks.get_key();

        let mut client_crypto = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PeerVerifier {
            key_store: key_store.clone(),
            allow_unknown,
        }))
        .with_client_auth_cert(vec![cert], key.into())?;

        client_crypto.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
        // Security: disable 0-RTT early data to prevent replay attacks.
        // Early data is not authenticated against replay, so a network attacker
        // could capture and re-send 0-RTT payloads (e.g. clipboard, file requests,
        // telephony commands) to repeat actions without the user's knowledge.
        client_crypto.enable_early_data = false;

        let mut client_config = ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto)
                .map_err(|e| ConnectedError::Tls(rustls::Error::General(e.to_string())))?,
        ));

        client_config.transport_config(Arc::new(Self::create_transport_config()));

        Ok(client_config)
    }

    pub async fn connect(&self, addr: SocketAddr) -> Result<Connection> {
        let addr = self.scoped_addr_for_aware(addr);
        let canonical = ConnectionCache::canonicalize_addr(&addr);

        // Fast path: reuse a cached connection — but only when its peer is
        // currently trusted (or unpaired, i.e. awaiting re-approval).
        //
        // The reverse-path warmer deliberately caches connections to *untrusted*
        // discovered peers so that a first pairing handshake can travel back over
        // a peer-initiated connection (see ensure_peer_connection). Strict sends
        // must not inherit that shortcut: reusing a warmed untrusted connection
        // here would silently bypass this dialer's certificate verification.
        // Treat such entries as a cache miss and dial fresh — the strict
        // PeerVerifier then decides (trusted / unpaired / pairing mode).
        {
            let mut cache = self.connection_cache.write();
            if let Some(conn) = cache.get(&addr) {
                let peer_ok = match Self::get_peer_fingerprint(&conn) {
                    Some(fp) => {
                        let ks = self.key_store.read();
                        ks.is_trusted(&fp) || ks.is_unpaired(&fp)
                    }
                    None => false,
                };
                if peer_ok {
                    debug!("Reusing cached connection to {}", addr);
                    return Ok(conn);
                }
                debug!(
                    "Cached connection to {} is not trusted; dialing fresh with strict verification",
                    addr
                );
            }
        }
        // cache guard is dropped here — no parking_lot guard held across awaits.

        // Prevent TOCTOU race: if another task is already connecting to this
        // address, wait for it to finish and then check the cache again.
        let already_connecting = {
            let mut in_progress = self.connecting.lock().await;
            if in_progress.contains(&canonical) {
                true
            } else {
                in_progress.insert(canonical);
                false
            }
        };

        if already_connecting {
            // Another task owns the dial. Wait for it to publish a connection or
            // release the marker. If it remains stuck, fail this caller instead
            // of starting a second dial against the same peer.
            let deadline = Instant::now() + CONNECT_TIMEOUT;
            loop {
                let cached = {
                    let mut cache = self.connection_cache.write();
                    cache.get(&addr)
                };
                if let Some(conn) = cached {
                    debug!(
                        "Reusing connection to {} (created by concurrent task)",
                        addr
                    );
                    return Ok(conn);
                }

                let now = Instant::now();
                if now >= deadline {
                    return Err(ConnectedError::Timeout(format!(
                        "Another connection attempt to {} is still in progress",
                        addr
                    )));
                }

                tokio::time::sleep((deadline - now).min(Duration::from_millis(50))).await;
                let mut in_progress = self.connecting.lock().await;
                if !in_progress.contains(&canonical) {
                    // The previous owner finished unsuccessfully. Atomically
                    // claim the slot before dialing so a third caller cannot
                    // race us into a duplicate connection.
                    in_progress.insert(canonical);
                    break;
                }
            }
        } else {
            // The initial caller already owns the marker. The guard below will
            // release it on every success and failure path.
            debug!("Reserved connection slot for {}", addr);
        }

        // Guard: always remove from `connecting` when we leave this scope.
        let _connecting_guard = ConnectingGuard {
            connecting: self.connecting.clone(),
            addr: canonical,
        };

        info!("Establishing new QUIC connection to {}", addr);

        let endpoint = self.get_endpoint_for_addr(&addr);
        let connecting =
            endpoint.connect_with(self.client_config.clone(), addr, "connected.local")?;

        let connection = timeout(CONNECT_TIMEOUT, connecting)
            .await
            .map_err(|_| {
                warn!("Connection to {} timed out after {:?}", addr, CONNECT_TIMEOUT);
                ConnectedError::Timeout(format!(
                    "Connection to {} timed out after {:?}. Ensure the device is online and reachable. If the peer is discovered but connections always time out, its host firewall is likely dropping inbound UDP — allow the peer's listen port (default UDP {}) on the target device.",
                    addr, CONNECT_TIMEOUT, crate::DEFAULT_QUIC_PORT
                ))
            })?
            .map_err(|e| {
                warn!("Connection to {} failed: {}", addr, e);
                ConnectedError::Connection(format!("Failed to connect to {}: {}", addr, e))
            })?;

        info!("Connected to {} (RTT: {:?})", addr, connection.rtt());

        {
            let mut cache = self.connection_cache.write();
            cache.insert(addr, connection.clone());
        }

        self.spawn_connection_handler(connection.clone(), addr);

        Ok(connection)
    }

    pub async fn connect_allow_unknown(&self, addr: SocketAddr) -> Result<Connection> {
        let addr = self.scoped_addr_for_aware(addr);
        let canonical = ConnectionCache::canonicalize_addr(&addr);

        // Fast path: reuse a cached connection.
        {
            let mut cache = self.connection_cache.write();
            if let Some(conn) = cache.get(&addr) {
                debug!("Reusing cached connection (allow_unknown) to {}", addr);
                return Ok(conn);
            }
        }

        let already_connecting = {
            let mut in_progress = self.connecting.lock().await;
            if in_progress.contains(&canonical) {
                true
            } else {
                in_progress.insert(canonical);
                false
            }
        };

        if already_connecting {
            let deadline = Instant::now() + CONNECT_TIMEOUT;
            loop {
                let mut in_progress = self.connecting.lock().await;
                if !in_progress.contains(&canonical) {
                    in_progress.insert(canonical);
                    break;
                }

                drop(in_progress);
                let cached = {
                    let mut cache = self.connection_cache.write();
                    cache.get(&addr)
                };
                if let Some(conn) = cached {
                    debug!(
                        "Reusing connection (allow_unknown) to {} (created by concurrent task)",
                        addr
                    );
                    return Ok(conn);
                }

                let now = Instant::now();
                if now >= deadline {
                    return Err(ConnectedError::Timeout(format!(
                        "Another connection attempt to {} is still in progress",
                        addr
                    )));
                }
                tokio::time::sleep((deadline - now).min(Duration::from_millis(50))).await;
            }

            // Mirror `connect()`: claim the slot ourselves before dialing.
            // Without this, our own attempt would be invisible to concurrent
            // callers (duplicate dials) and the ConnectingGuard below would
            // prematurely delete another task's in-progress marker on drop.
            {
                let mut in_progress = self.connecting.lock().await;
                in_progress.insert(canonical);
            }
        }

        let _connecting_guard = ConnectingGuard {
            connecting: self.connecting.clone(),
            addr: canonical,
        };

        info!(
            "Establishing new QUIC connection (allow unknown) to {}",
            addr
        );

        let endpoint = self.get_endpoint_for_addr(&addr);
        let connecting = endpoint.connect_with(
            self.client_config_allow_unknown.clone(),
            addr,
            "connected.local",
        )?;

        let connection = timeout(CONNECT_TIMEOUT, connecting)
            .await
            .map_err(|_| {
                warn!(
                    "Connection to {} timed out after {:?}",
                    addr, CONNECT_TIMEOUT
                );
                ConnectedError::Timeout(format!(
                    "Connection to {} timed out after {:?}. Ensure the device is online and reachable. If the peer is discovered but connections always time out, its host firewall is likely dropping inbound UDP — allow the peer's listen port (default UDP {}) on the target device.",
                    addr, CONNECT_TIMEOUT, crate::DEFAULT_QUIC_PORT
                ))
            })?
            .map_err(|e| {
                warn!("Connection to {} failed: {}", addr, e);
                ConnectedError::Connection(format!("Failed to connect to {}: {}", addr, e))
            })?;

        info!("Connected to {} (RTT: {:?})", addr, connection.rtt());

        // Insert into connection cache so subsequent requests reuse this connection
        {
            let mut cache = self.connection_cache.write();
            cache.insert(addr, connection.clone());
        }

        self.spawn_connection_handler(connection.clone(), addr);

        Ok(connection)
    }

    pub fn invalidate_connection(&self, addr: &SocketAddr, reason: &[u8]) {
        let addr = self.scoped_addr_for_aware(*addr);
        let mut cache = self.connection_cache.write();
        match cache.remove(&addr) {
            Some(connection) => {
                // Close the QUIC connection gracefully
                connection.close(VarInt::from_u32(0), reason);
                info!("Closed and invalidated connection to {}", addr);
            }
            _ => {
                debug!("No cached connection to invalidate for {}", addr);
            }
        }
    }

    pub fn invalidate_connection_by_fingerprint(&self, fingerprint: &str, reason: &[u8]) {
        let mut cache = self.connection_cache.write();
        let mut to_remove = Vec::new();

        for (addr, cached) in cache.connections.iter() {
            if let Some(fp) = Self::get_peer_fingerprint(&cached.connection)
                && fp == fingerprint
            {
                to_remove.push(*addr);
            }
        }

        for addr in to_remove {
            if let Some(cached) = cache.connections.remove(&addr) {
                cached.connection.close(VarInt::from_u32(0), reason);
                info!(
                    "Closed and invalidated connection to {} (fingerprint match)",
                    addr
                );
            }
        }
    }

    pub fn register_connection_alias(&self, original: SocketAddr, alias: SocketAddr) {
        self.connection_cache
            .write()
            .register_alias(original, alias);
    }

    /// Non-dialing probe: true when a live (not closed) connection is cached
    /// for `addr` — whether we dialed it or accepted it inbound (including
    /// via a handshake-registered alias for the peer's listen address).
    /// Used by the peer warmer to skip redundant dials.
    pub fn has_live_connection(&self, addr: &SocketAddr) -> bool {
        let addr = self.scoped_addr_for_aware(*addr);
        let mut cache = self.connection_cache.write();
        cache.get(&addr).is_some()
    }

    pub async fn get_connection_fingerprint(&self, addr: SocketAddr) -> Option<String> {
        let addr = self.scoped_addr_for_aware(addr);
        let cache = self.connection_cache.read();
        let key = ConnectionCache::canonicalize_addr(&addr);
        if let Some(cached) = cache.connections.get(&key) {
            let close_reason = cached.connection.close_reason();
            if close_reason.is_none() {
                let fp = Self::get_peer_fingerprint(&cached.connection);
                if fp.is_some() {
                    debug!(
                        "Got fingerprint for {}: {:?}",
                        addr,
                        fp.as_ref().map(|s| &s[..16.min(s.len())])
                    );
                } else {
                    warn!(
                        "Connection to {} exists but could not get peer fingerprint (no peer identity?)",
                        addr
                    );
                }
                return fp;
            } else {
                warn!(
                    "Connection to {} is closed (reason: {:?}), cannot get fingerprint",
                    addr, close_reason
                );
            }
        } else {
            warn!(
                "No cached connection found for {} (cache has {} connections)",
                addr,
                cache.connections.len()
            );
        }
        None
    }

    pub fn cleanup_stale_connections(&self) {
        let mut cache = self.connection_cache.write();
        let before = cache.connections.len();
        let now = std::time::Instant::now();

        // On a fresh boot, `Instant::now()` may be very close to the epoch,
        // so `checked_sub` returns `None`.  Using `unwrap_or(now)` would set
        // cutoff == now, making *every* connection look stale and wiping the
        // cache.  Instead, skip time-based eviction when the uptime is too
        // short; we still remove closed connections.
        let cutoff = now.checked_sub(Duration::from_secs(300));

        cache.connections.retain(|_, v| {
            // Always remove connections that have been closed.
            if v.connection.close_reason().is_some() {
                return false;
            }
            // If uptime is long enough for a meaningful cutoff, evict stale entries.
            if let Some(c) = cutoff {
                return v.last_used > c;
            }
            // Uptime too short — keep the connection.
            true
        });

        let after = cache.connections.len();
        if before != after {
            debug!("Cleaned up {} stale connections", before - after);
        }
    }

    pub async fn send_ping(&self, target_addr: SocketAddr, peer_version: u32) -> Result<Duration> {
        let start = std::time::Instant::now();
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let connection = self.connect(target_addr).await?;

        let (mut send, mut recv) = timeout(CONNECT_TIMEOUT, connection.open_bi())
            .await
            .map_err(|_| ConnectedError::Timeout("opening ping stream timed out".to_string()))?
            .map_err(|e| {
                self.invalidate_connection(&target_addr, Self::CLOSE_REASON_STALE);
                ConnectedError::Connection(e.to_string())
            })?;

        // Write Stream Type
        send.write_all(&[Self::STREAM_TYPE_CONTROL]).await?;

        let ping = Message::Ping {
            from_id: self.local_id.clone(),
            timestamp,
        };

        let ping_data = crate::codec::encode_message(&ping, peer_version)?;
        let len_bytes = (ping_data.len() as u32).to_be_bytes();
        send.write_all(&len_bytes).await?;
        send.write_all(&ping_data).await?;
        send.finish()?;

        let response = timeout(PING_TIMEOUT, async {
            let mut len_buf = [0u8; 4];
            recv.read_exact(&mut len_buf)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            let msg_len = u32::from_be_bytes(len_buf) as usize;
            if msg_len > MAX_MESSAGE_SIZE {
                return Err(std::io::Error::other("ping response exceeds size limit"));
            }
            Self::read_chunked(&mut recv, msg_len).await
        })
        .await;

        match response {
            Ok(Ok(data)) => {
                let (message, _) = crate::codec::decode_message(&data)?;
                match message {
                    Message::Pong {
                        from_id,
                        timestamp: pong_ts,
                    } => {
                        if pong_ts == timestamp {
                            let rtt = start.elapsed();
                            info!(
                                "Ping successful to {} (RTT: {:?}, QUIC RTT: {:?})",
                                from_id,
                                rtt,
                                connection.rtt()
                            );
                            Ok(rtt)
                        } else {
                            Err(ConnectedError::PingFailed("Timestamp mismatch".to_string()))
                        }
                    }
                    _ => Err(ConnectedError::PingFailed(
                        "Unexpected response".to_string(),
                    )),
                }
            }
            Ok(Err(e)) => {
                self.invalidate_connection(&target_addr, Self::CLOSE_REASON_STALE);
                Err(ConnectedError::PingFailed(e.to_string()))
            }
            Err(_) => {
                self.invalidate_connection(&target_addr, Self::CLOSE_REASON_STALE);
                Err(ConnectedError::Timeout("Ping timeout".to_string()))
            }
        }
    }

    pub const STREAM_TYPE_CONTROL: u8 = 1;

    pub const STREAM_TYPE_FILE: u8 = 2;

    pub const STREAM_TYPE_FS: u8 = 3;

    /// Dedicated long-lived remote keyboard/pointer stream.
    pub const STREAM_TYPE_INPUT: u8 = 4;

    /// Authenticated node/server RPC stream (NodeInfo/status for now).
    pub const STREAM_TYPE_NODE: u8 = 5;

    #[allow(clippy::too_many_arguments)]
    pub async fn start_server(
        &self,
        message_tx: mpsc::Sender<(SocketAddr, String, Message, Option<SendStream>)>,
        file_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        fs_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        input_stream_tx: mpsc::Sender<InputStreamItem>,
        node_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
    ) -> Result<()> {
        {
            let mut handlers = self.handlers.write();
            *handlers = Some(TransportHandlers {
                message_tx: message_tx.clone(),
                file_stream_tx: file_stream_tx.clone(),
                fs_stream_tx: fs_stream_tx.clone(),
                input_stream_tx: input_stream_tx.clone(),
                node_stream_tx: node_stream_tx.clone(),
            });
        }

        let endpoint = self.endpoint.clone();
        let local_id = self.local_id.clone();
        let connection_cache = self.connection_cache.clone();
        let key_store = self.key_store.clone();

        // Also spawn listeners on any WiFi Aware endpoints configured before startup.
        let aware_endpoints: Vec<Endpoint> =
            self.aware_endpoints.read().values().cloned().collect();
        for aware_ep in aware_endpoints {
            self.spawn_aware_accept_loop(aware_ep);
        }

        tokio::spawn(async move {
            info!("QUIC server started, waiting for connections");
            Self::accept_loop(
                endpoint,
                message_tx,
                file_stream_tx,
                fs_stream_tx,
                input_stream_tx,
                node_stream_tx,
                local_id,
                connection_cache,
                key_store,
            )
            .await;
        });

        Ok(())
    }

    /// Read exactly `len` bytes from `recv`, growing the buffer incrementally
    /// in fixed-size chunks instead of allocating `len` bytes up-front.
    ///
    /// Security: a malicious peer controls `len` (the frame header). Reading
    /// chunk-by-chunk avoids a single up-front allocation; the total remains
    /// bounded by the transport's `MAX_MESSAGE_SIZE` frame limit.
    pub(crate) async fn read_chunked(
        recv: &mut RecvStream,
        len: usize,
    ) -> std::io::Result<Vec<u8>> {
        const CHUNK_SIZE: usize = 64 * 1024;
        let mut data: Vec<u8> = Vec::new();
        let mut remaining = len;
        while remaining > 0 {
            let to_read = remaining.min(CHUNK_SIZE);
            let start = data.len();
            data.resize(start + to_read, 0);
            recv.read_exact(&mut data[start..])
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            remaining -= to_read;
        }
        Ok(data)
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_connection(
        connection: Connection,
        remote_addr: SocketAddr,
        message_tx: mpsc::Sender<(SocketAddr, String, Message, Option<SendStream>)>,
        file_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        fs_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        input_stream_tx: mpsc::Sender<InputStreamItem>,
        node_stream_tx: mpsc::Sender<(String, SendStream, RecvStream)>,
        local_id: String,
        key_store: Arc<RwLock<KeyStore>>,
    ) -> Result<()> {
        let mut fingerprint =
            Self::get_peer_fingerprint(&connection).unwrap_or_else(|| "unknown".to_string());
        let stream_semaphore = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT_STREAM_HANDLERS));

        loop {
            match connection.accept_bi().await {
                Ok((send, mut recv)) => {
                    let stream_permit = match stream_semaphore.clone().acquire_owned().await {
                        Ok(permit) => permit,
                        Err(_) => break,
                    };
                    // Read Stream Type

                    let mut type_buf = [0u8; 1];

                    let header_result =
                        tokio::time::timeout(STREAM_HEADER_TIMEOUT, recv.read_exact(&mut type_buf))
                            .await;
                    if header_result.is_err() || header_result.is_ok_and(|result| result.is_err()) {
                        continue;
                    }

                    if fingerprint == "unknown"
                        && let Some(fp) = Self::get_peer_fingerprint(&connection)
                    {
                        fingerprint = fp;
                    }

                    match type_buf[0] {
                        Self::STREAM_TYPE_CONTROL => {
                            let tx = message_tx.clone();
                            let fp = fingerprint.clone();
                            let lid = local_id.clone();

                            tokio::spawn(async move {
                                let _stream_permit = stream_permit;
                                let mut len_buf = [0u8; 4];

                                // Bound the length-prefix read as well: the peer already
                                // sent the stream type byte, so the prefix must follow
                                // promptly. A silent peer must not hold this permit.
                                let len_result = tokio::time::timeout(
                                    STREAM_HEADER_TIMEOUT,
                                    recv.read_exact(&mut len_buf),
                                )
                                .await;
                                if len_result.is_err() || len_result.is_ok_and(|r| r.is_err()) {
                                    return;
                                }

                                let msg_len = u32::from_be_bytes(len_buf) as usize;

                                if msg_len == 0 || msg_len > MAX_MESSAGE_SIZE {
                                    return;
                                }

                                // Chunked read: never trust the declared length with a
                                // single up-front allocation (see read_chunked docs).
                                // The timeout keeps a stalled body from pinning this
                                // stream-handler permit forever (slowloris DoS).
                                let data = match tokio::time::timeout(
                                    CONTROL_MESSAGE_TIMEOUT,
                                    Self::read_chunked(&mut recv, msg_len),
                                )
                                .await
                                {
                                    Ok(Ok(d)) => d,
                                    _ => return,
                                };

                                let (message, wire_format): (Message, _) =
                                    match crate::codec::decode_message(&data) {
                                        Ok(m) => m,
                                        Err(e) => {
                                            debug!("Failed to parse message: {}", e);
                                            return;
                                        }
                                    };

                                debug!(
                                    "Received message from {} ({}): {:?}",
                                    remote_addr, fp, message
                                );

                                match &message {
                                    Message::Ping { timestamp, .. } => {
                                        let pong = Message::Pong {
                                            from_id: lid,
                                            timestamp: *timestamp,
                                        };

                                        let peer_version = match wire_format {
                                            crate::codec::WireFormat::V1Json => 1,
                                            crate::codec::WireFormat::Postcard => {
                                                crate::PROTOCOL_VERSION
                                            }
                                        };
                                        if let Ok(pong_data) =
                                            crate::codec::encode_message(&pong, peer_version)
                                        {
                                            let len_bytes = (pong_data.len() as u32).to_be_bytes();
                                            let mut send = send;
                                            let _ = send.write_all(&len_bytes).await;
                                            let _ = send.write_all(&pong_data).await;
                                            let _ = send.finish();
                                        }
                                    }
                                    Message::Handshake { .. } => {
                                        let _ =
                                            tx.send((remote_addr, fp, message, Some(send))).await;
                                    }
                                    _ => {
                                        let _ = tx.send((remote_addr, fp, message, None)).await;
                                    }
                                }
                            });
                        }

                        Self::STREAM_TYPE_FILE => {
                            // Hand off the stream to the file handler

                            info!("Received File Stream from {}", fingerprint);
                            let _stream_permit = stream_permit;

                            let _ = file_stream_tx.send((fingerprint.clone(), send, recv)).await;
                        }

                        Self::STREAM_TYPE_FS => {
                            info!("Received Filesystem Stream from {}", fingerprint);
                            let _stream_permit = stream_permit;
                            let _ = fs_stream_tx.send((fingerprint.clone(), send, recv)).await;
                        }

                        Self::STREAM_TYPE_NODE => {
                            info!("Received Node/Server RPC Stream from {}", fingerprint);
                            let _stream_permit = stream_permit;
                            let _ = node_stream_tx.send((fingerprint.clone(), send, recv)).await;
                        }

                        Self::STREAM_TYPE_INPUT => {
                            // Remote input can type and click on this machine, so
                            // require the same TLS-fingerprint trust as clipboard
                            // and remote commands. The client checks again before
                            // injecting anything.
                            if !key_store.read().is_trusted(&fingerprint) {
                                warn!(
                                    "Rejected remote-input stream from untrusted peer {} ({})",
                                    fingerprint, remote_addr
                                );
                                continue;
                            }

                            info!("Received remote-input stream from {}", fingerprint);
                            if input_stream_tx
                                .send((remote_addr, fingerprint.clone(), send, recv, stream_permit))
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }

                        _ => {
                            warn!("Unknown stream type: {}", type_buf[0]);
                        }
                    }
                }

                Err(quinn::ConnectionError::ApplicationClosed(reason)) => {
                    debug!(
                        "Connection closed by peer: {} (reason: {:?})",
                        remote_addr, reason
                    );

                    if reason.reason == Self::CLOSE_REASON_UNPAIRED {
                        let (device_id_opt, already_unpaired) = {
                            let ks = key_store.read();
                            let info = ks.get_peer_info(&fingerprint).and_then(|p| p.device_id);
                            (info, ks.is_unpaired(&fingerprint))
                        };

                        if already_unpaired {
                            debug!(
                                "Peer {} disconnected with 'unpaired' reason but already unpaired locally, ignoring",
                                fingerprint
                            );
                        } else if let Some(device_id) = device_id_opt {
                            info!(
                                "Peer {} ({}) disconnected with 'unpaired' reason. Triggering unpair.",
                                device_id, fingerprint
                            );
                            let _ = message_tx
                                .send((
                                    remote_addr,
                                    fingerprint.clone(),
                                    Message::DeviceUnpaired { device_id },
                                    None,
                                ))
                                .await;
                        } else {
                            warn!(
                                "Peer closed with 'unpaired' but device_id not found for fingerprint {}",
                                fingerprint
                            );
                        }
                    }

                    break;
                }

                Err(quinn::ConnectionError::LocallyClosed) => {
                    debug!("Connection closed locally: {}", remote_addr);

                    break;
                }

                Err(quinn::ConnectionError::TimedOut) => {
                    debug!("Connection timed out: {}", remote_addr);

                    break;
                }

                Err(e) => {
                    error!("Stream error: {}", e);

                    break;
                }
            }
        }

        Ok(())
    }

    pub async fn open_stream(
        &self,
        addr: SocketAddr,
        stream_type: u8,
    ) -> Result<(SendStream, RecvStream)> {
        let connection = self.connect(addr).await?;

        // `open_bi` waits for peer stream credit (MAX_STREAMS). A peer that
        // never grants any must not hang this call forever.
        let (mut send, recv) = timeout(CONNECT_TIMEOUT, connection.open_bi())
            .await
            .map_err(|_| ConnectedError::Timeout("opening stream timed out".to_string()))??;

        send.write_all(&[stream_type]).await?;

        Ok((send, recv))
    }

    /// Open a control stream on a connection that explicitly tolerates unknown
    /// peer certificates. Used for outbound pairing handshakes so that
    /// initiating a pair does not have to flip the global pairing-mode flag
    /// (which would leave a 120 s accept-anyone window open on every attempt).
    pub async fn open_stream_allow_unknown(
        &self,
        addr: SocketAddr,
        stream_type: u8,
    ) -> Result<(SendStream, RecvStream)> {
        let connection = self.connect_allow_unknown(addr).await?;

        // See `open_stream`: bounded wait for peer stream credit.
        let (mut send, recv) = timeout(CONNECT_TIMEOUT, connection.open_bi())
            .await
            .map_err(|_| ConnectedError::Timeout("opening stream timed out".to_string()))??;

        send.write_all(&[stream_type]).await?;

        Ok((send, recv))
    }

    fn get_peer_fingerprint(connection: &Connection) -> Option<String> {
        let identity = match connection.peer_identity() {
            Some(id) => id,
            None => {
                debug!("No peer identity available for connection");
                return None;
            }
        };
        let certs = match identity.downcast_ref::<Vec<rustls::pki_types::CertificateDer<'_>>>() {
            Some(c) => c,
            None => {
                debug!("Could not downcast peer identity to certificate chain");
                return None;
            }
        };
        if let Some(cert) = certs.first() {
            use sha2::{Digest, Sha256};
            let mut hasher = Sha256::new();
            hasher.update(cert.as_ref());
            Some(
                hasher
                    .finalize()
                    .iter()
                    .map(|b| format!("{:02x}", b))
                    .collect::<String>(),
            )
        } else {
            debug!("Certificate chain is empty");
            None
        }
    }

    /// True when `addr` cannot work on this host's main QUIC socket: a global
    /// IPv6 address while the socket is IPv4-only, or vice versa. Link-local
    /// IPv6 is exempt — it travels through the separate WiFi Aware endpoint.
    /// Used by the peer warmer to skip doomed dials (discovery delivers the
    /// other family shortly after); user-initiated sends still attempt
    /// whatever address the UI holds and fail fast with quinn's own error.
    pub fn is_unreachable_family(&self, addr: &SocketAddr) -> bool {
        if Self::is_link_local(addr) {
            return false;
        }
        let local_ip = match self.endpoint.local_addr() {
            Ok(a) => a.ip(),
            Err(_) => return false,
        };
        matches!(
            (local_ip, addr.ip()),
            (IpAddr::V4(_), IpAddr::V6(_)) | (IpAddr::V6(_), IpAddr::V4(_))
        )
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr().map_err(ConnectedError::Io)
    }

    pub async fn shutdown(&self) {
        {
            let cache = self.connection_cache.read();
            for (addr, cached) in cache.connections.iter() {
                debug!("Closing connection to {}", addr);
                cached.connection.close(VarInt::from_u32(0), b"shutdown");
            }
        }

        // Shut down all WiFi Aware endpoints if any were configured
        let aware_endpoints: Vec<Endpoint> =
            self.aware_endpoints.read().values().cloned().collect();
        for aware_ep in &aware_endpoints {
            aware_ep.close(VarInt::from_u32(0), b"shutdown");
        }
        for aware_ep in &aware_endpoints {
            aware_ep.wait_idle().await;
        }
        if !aware_endpoints.is_empty() {
            info!(
                "WiFi Aware QUIC endpoints shut down ({})",
                aware_endpoints.len()
            );
        }

        self.endpoint.close(VarInt::from_u32(0), b"shutdown");
        self.endpoint.wait_idle().await;
        info!("QUIC transport shut down");
    }
}

#[derive(Debug)]
struct PeerVerifier {
    key_store: Arc<RwLock<KeyStore>>,
    allow_unknown: bool,
}

impl rustls::client::danger::ServerCertVerifier for PeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(end_entity.as_ref());
        let fingerprint = hasher
            .finalize()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>();

        let ks = self.key_store.read();

        // Always reject blocked peers, regardless of pairing mode
        if ks.is_blocked(&fingerprint) {
            warn!("Rejected BLOCKED peer: {}", fingerprint);
            return Err(rustls::Error::General("Peer is blocked".to_string()));
        }

        if ks.is_trusted(&fingerprint) {
            debug!("Accepted trusted peer: {}", fingerprint);
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        // Unpaired peers can connect but will need to go through pairing request
        // Allow connection so handshake message can be processed
        if ks.is_unpaired(&fingerprint) {
            info!(
                "Allowing UNPAIRED peer (will require re-pairing): {}",
                fingerprint
            );
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        // Only allow unknown peers if pairing mode is enabled
        // or if this connection explicitly allows unknown peers (e.g. file transfer).
        if self.allow_unknown || ks.is_pairing_mode() {
            let reason = if self.allow_unknown {
                "ALLOW_UNKNOWN"
            } else {
                "PAIRING_MODE"
            };
            info!("Allowing unknown peer ({}): {}", reason, fingerprint);
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }

        // Reject unknown peers when not in pairing mode
        warn!(
            "Rejected unknown peer (not in pairing mode): {}",
            fingerprint
        );
        Err(rustls::Error::General(
            "Unknown peer - enable pairing mode to connect".to_string(),
        ))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[derive(Debug)]
struct ClientVerifier {
    key_store: Arc<RwLock<KeyStore>>,
}

impl rustls::server::danger::ClientCertVerifier for ClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(end_entity.as_ref());
        let fingerprint = hasher
            .finalize()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>();

        let ks = self.key_store.read();

        // Always reject blocked peers
        if ks.is_blocked(&fingerprint) {
            warn!("Rejected BLOCKED client: {}", fingerprint);
            return Err(rustls::Error::General("Client is blocked".to_string()));
        }

        if ks.is_trusted(&fingerprint) {
            debug!("Accepted trusted client: {}", fingerprint);
            return Ok(rustls::server::danger::ClientCertVerified::assertion());
        }

        // Unpaired clients can connect but will trigger pairing request
        if ks.is_unpaired(&fingerprint) {
            info!(
                "Allowing UNPAIRED client (will require re-pairing): {}",
                fingerprint
            );
            return Ok(rustls::server::danger::ClientCertVerified::assertion());
        }

        // Allow unknown clients to establish TLS connections so that pairing
        // handshake messages can be delivered.  The application layer already
        // enforces trust for every operation:
        //   • Handshake   → shows a pairing dialog (requires user approval)
        //   • Clipboard / MediaControl / Telephony → silently dropped if untrusted
        //   • File / Filesystem streams → rejected if untrusted
        // Blocking unknown clients here would prevent initial pairing from the
        // remote side (the remote device has no way to enable our pairing mode).
        info!(
            "Allowing unknown client (will require pairing approval): {}",
            fingerprint
        );
        Ok(rustls::server::danger::ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::aws_lc_rs::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::Message;

    #[test]
    fn select_aware_key_matches_peer_or_single_endpoint() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

        fn link_local(addr: &str) -> Ipv6Addr {
            addr.parse().expect("valid link-local literal")
        }

        let a = link_local("fe80::1");
        let b = link_local("fe80::2");
        let c = link_local("fe80::3");
        let target = SocketAddr::new(IpAddr::V6(b), 4444);

        // Exact peer match wins when several peers are registered.
        assert_eq!(
            super::QuicTransport::select_aware_key(&target, &[a, b]),
            Some(b)
        );
        // A single registered endpoint is an unambiguous fallback...
        assert_eq!(
            super::QuicTransport::select_aware_key(&target, &[a]),
            Some(a)
        );
        // ...but multiple registered peers without a match must not guess.
        assert_eq!(
            super::QuicTransport::select_aware_key(&target, &[a, c]),
            None
        );
        // Non-link-local targets never use a NAN endpoint.
        let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4444);
        assert_eq!(super::QuicTransport::select_aware_key(&lan, &[a]), None);
    }

    #[test]
    fn hello_round_trips_on_both_wire_formats() {
        let hello = Message::Hello {
            device_id: "peer-id".to_string(),
            device_name: "Peer".to_string(),
            listening_port: 47999,
        };
        for version in [1, crate::PROTOCOL_VERSION] {
            let data = crate::codec::encode_message(&hello, version).expect("hello should encode");
            let (decoded, _) =
                crate::codec::decode_message::<Message>(&data).expect("hello should decode");
            match decoded {
                Message::Hello {
                    device_id,
                    device_name,
                    listening_port,
                } => {
                    assert_eq!(device_id, "peer-id");
                    assert_eq!(device_name, "Peer");
                    assert_eq!(listening_port, 47999);
                }
                _ => panic!("expected Hello, version {}", version),
            }
        }
    }

    /// Wire-safety pin: `Message::Hello` must stay the LAST variant.
    /// Postcard encodes the variant index, so an old peer decodes an unknown
    /// trailing index as an error (message dropped, harmless). If a variant
    /// were ever inserted before Hello, old peers could misparse a Hello as a
    /// different, actionable message. This test forces that to be deliberate.
    #[test]
    fn hello_stays_the_last_message_variant() {
        let hello = Message::Hello {
            device_id: String::new(),
            device_name: String::new(),
            listening_port: 0,
        };
        let data = crate::codec::encode_message(&hello, crate::PROTOCOL_VERSION)
            .expect("hello should encode");
        // [MAGIC_POSTCARD, variant-index, ...]; single-byte index while < 128.
        let hello_index = data[1];
        let predecessors = [
            Message::Ping {
                from_id: String::new(),
                timestamp: 0,
            },
            Message::HandshakeReject {
                device_id: String::new(),
                reason: None,
            },
            Message::DeviceUnpaired {
                device_id: String::new(),
            },
        ];
        for msg in predecessors {
            let data = crate::codec::encode_message(&msg, crate::PROTOCOL_VERSION)
                .expect("message should encode");
            assert!(
                data[1] < hello_index,
                "Hello must remain the last Message variant for old-peer safety"
            );
        }
    }

    #[test]
    fn legacy_handshake_without_version_defaults_to_v1() {
        let mut value = serde_json::to_value(Message::Handshake {
            device_id: "peer".to_string(),
            device_name: "Peer".to_string(),
            listening_port: 44444,
            protocol_version: crate::PROTOCOL_VERSION,
        })
        .expect("handshake should serialize");
        value
            .get_mut("Handshake")
            .and_then(serde_json::Value::as_object_mut)
            .expect("handshake should be externally tagged")
            .remove("protocol_version");

        let decoded: Message = serde_json::from_value(value).expect("legacy handshake decodes");
        match decoded {
            Message::Handshake {
                protocol_version, ..
            } => assert_eq!(protocol_version, 1),
            _ => panic!("expected handshake"),
        }
    }
}
