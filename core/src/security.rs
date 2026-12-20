use crate::error::{ConnectedError, Result, is_transient_io_error};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

/// Restrict a file or directory so that only the current user can access it.
///
/// On Unix this is handled via `chmod 0600` (files) / `chmod 0700` (dirs) elsewhere.
/// On Windows we use the built-in `icacls` command to:
///   1. Remove all inherited ACEs.
///   2. Grant full control to the current user (%USERNAME%) with inheritance
///      flags (OI)(CI) so child files/subdirectories inherit the ACE.
///   3. Grant full control to SYSTEM so that OS services (backup, indexing,
///      etc.) continue to function.
///
/// This avoids adding a heavy `windows-sys` dependency while achieving
/// owner-only access semantics equivalent to Unix `0600`/`0700`.
#[cfg(windows)]
fn restrict_path_to_current_user(path: &std::path::Path) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let whoami_exe = format!("{}\\System32\\whoami.exe", system_root);
    let icacls_exe = format!("{}\\System32\\icacls.exe", system_root);

    // Best-effort: log warnings on failure but don't abort — the application
    // should still function even if ACLs cannot be set (e.g. network drives).
    let path_str = match path.to_str() {
        Some(s) => s.to_string(),
        None => {
            warn!(
                "Cannot restrict ACLs for {:?}: path is not valid UTF-8",
                path
            );
            return;
        }
    };

    let username = match std::process::Command::new(&whoami_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => {
            warn!("Cannot restrict ACLs: failed to get current user via whoami");
            return;
        }
    };

    // Check whether we can actually read the path before modifying ACLs.
    // If we can't even stat it, there is no point stripping inheritance
    // (which would make things worse).
    if let Err(e) = std::fs::metadata(path) {
        warn!(
            "Cannot access {:?} to restrict ACLs ({}); skipping ACL modification",
            path, e
        );
        return;
    }

    let is_dir = path.is_dir();

    // Step 1: Grant full control to the current user BEFORE removing
    // inheritance.  This ensures we never leave the object in a state
    // with an empty DACL (which would lock everyone out).
    //
    // For directories we use (OI)(CI)(F) so that child files and
    // subdirectories inherit the ACE.  For plain files inheritance
    // flags are unnecessary, so we use just (F).
    let ace = if is_dir {
        format!("{}:(OI)(CI)(F)", username)
    } else {
        format!("{}:(F)", username)
    };

    let grant = std::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .arg("/grant")
        .arg(&ace)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    match grant {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                "icacls /grant failed for {:?} (exit code {:?}); skipping further ACL changes",
                path,
                status.code()
            );
            return;
        }
        Err(e) => {
            warn!(
                "Failed to run icacls /grant for {:?}: {}; skipping further ACL changes",
                path, e
            );
            return;
        }
    }

    // Step 2: Now that we have an explicit ACE, safely remove inherited ACEs.
    let strip = std::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .args(["/inheritance:r"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    match strip {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                "icacls /inheritance:r failed for {:?} (exit code {:?})",
                path,
                status.code()
            );
            // The explicit grant above still tightened access, so this is
            // non-fatal — inherited ACEs just remain.
        }
        Err(e) => {
            warn!("Failed to run icacls /inheritance:r for {:?}: {}", path, e);
        }
    }

    // Step 3: Also grant SYSTEM full control so that OS services (backup,
    // search indexing, Windows Update, etc.) continue to function.
    let system_ace = if is_dir {
        "SYSTEM:(OI)(CI)(F)"
    } else {
        "SYSTEM:(F)"
    };

    let grant_system = std::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .arg("/grant")
        .arg(system_ace)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    match grant_system {
        Ok(status) if status.success() => {
            // Success — SYSTEM access restored.
        }
        Ok(status) => {
            warn!(
                "icacls /grant SYSTEM failed for {:?} (exit code {:?})",
                path,
                status.code()
            );
        }
        Err(e) => {
            warn!("Failed to run icacls /grant SYSTEM for {:?}: {}", path, e);
        }
    }
}

/// Async variant of [`restrict_path_to_current_user`] for async contexts.
///
/// Uses `tokio::process::Command` and `tokio::fs::metadata` so the tokio
/// worker is not blocked while `whoami.exe`/`icacls.exe` run.
#[cfg(windows)]
async fn restrict_path_to_current_user_async(path: &std::path::Path) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let whoami_exe = format!("{}\\System32\\whoami.exe", system_root);
    let icacls_exe = format!("{}\\System32\\icacls.exe", system_root);

    let path_str = match path.to_str() {
        Some(s) => s.to_string(),
        None => {
            warn!(
                "Cannot restrict ACLs for {:?}: path is not valid UTF-8",
                path
            );
            return;
        }
    };

    let username = match tokio::process::Command::new(&whoami_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .await
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => {
            warn!("Cannot restrict ACLs: failed to get current user via whoami");
            return;
        }
    };

    if let Err(e) = tokio::fs::metadata(path).await {
        warn!(
            "Cannot access {:?} to restrict ACLs ({}); skipping ACL modification",
            path, e
        );
        return;
    }

    let is_dir = path.is_dir();
    let ace = if is_dir {
        format!("{}:(OI)(CI)(F)", username)
    } else {
        format!("{}:(F)", username)
    };

    let grant = tokio::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .arg("/grant")
        .arg(&ace)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    match grant {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                "icacls /grant failed for {:?} (exit code {:?}); skipping further ACL changes",
                path,
                status.code()
            );
            return;
        }
        Err(e) => {
            warn!(
                "Failed to run icacls /grant for {:?}: {}; skipping further ACL changes",
                path, e
            );
            return;
        }
    }

    let strip = tokio::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .args(["/inheritance:r"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    match strip {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                "icacls /inheritance:r failed for {:?} (exit code {:?})",
                path,
                status.code()
            );
        }
        Err(e) => {
            warn!("Failed to run icacls /inheritance:r for {:?}: {}", path, e);
        }
    }

    let system_ace = if is_dir {
        "SYSTEM:(OI)(CI)(F)"
    } else {
        "SYSTEM:(F)"
    };

    let grant_system = tokio::process::Command::new(&icacls_exe)
        .creation_flags(CREATE_NO_WINDOW)
        .arg(&path_str)
        .arg("/grant")
        .arg(system_ace)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;

    match grant_system {
        Ok(status) if status.success() => {}
        Ok(status) => {
            warn!(
                "icacls /grant SYSTEM failed for {:?} (exit code {:?})",
                path,
                status.code()
            );
        }
        Err(e) => {
            warn!("Failed to run icacls /grant SYSTEM for {:?}: {}", path, e);
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum PeerStatus {
    /// Device is trusted and can connect/transfer freely
    Trusted,
    /// Device is unpaired - keys preserved, requires re-pairing with user confirmation
    Unpaired,
    /// Device is blocked - all connections and data exchange are rejected
    Blocked,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct PeerInfo {
    pub fingerprint: String,
    pub status: PeerStatus,
    pub device_id: Option<String>,
    pub name: Option<String>,
    pub last_seen: u64,
}

#[derive(Serialize, Deserialize, Default, Debug)]
struct KnownPeers {
    // Fingerprint -> PeerInfo
    peers: HashMap<String, PeerInfo>,
}

#[derive(Debug)]
pub struct KeyStore {
    cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
    device_id: String,
    known_peers: KnownPeers,
    storage_dir: PathBuf,
    pairing_mode: bool,
    blocked_peers: std::collections::HashSet<String>,
}

impl KeyStore {
    /// Sync constructor for sync contexts (tests, FFI sync callers).
    ///
    /// NOTE: performs blocking file IO + `thread::sleep` retries. Do NOT
    /// call from async code — use [`Self::new_async`] instead.
    pub fn new(custom_path: Option<PathBuf>) -> Result<Self> {
        let storage_dir = if let Some(p) = custom_path {
            p
        } else {
            dirs::config_dir()
                .ok_or_else(|| {
                    ConnectedError::InitializationError("Could not find config dir".to_string())
                })?
                .join("connected")
        };

        if !storage_dir.exists() {
            std::fs::create_dir_all(&storage_dir).map_err(ConnectedError::Io)?;
        }

        // Restrict the storage directory itself so other users cannot list or
        // read identity/peer files. On Unix this is 0700; on Windows we set an
        // owner-only ACL.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o700);
            if let Err(e) = std::fs::set_permissions(&storage_dir, perms) {
                warn!("Failed to set storage directory permissions: {}", e);
            }
        }
        #[cfg(windows)]
        {
            restrict_path_to_current_user(&storage_dir);
        }

        let (cert, key, device_id) = Self::load_or_create_identity(&storage_dir)?;
        let known_peers = Self::load_known_peers(&storage_dir)?;

        // Build blocked peers set from known peers for fast TLS-level lookups
        let blocked_peers: std::collections::HashSet<String> = known_peers
            .peers
            .iter()
            .filter(|(_, p)| p.status == PeerStatus::Blocked)
            .map(|(fp, _)| fp.clone())
            .collect();

        Ok(Self {
            cert,
            key,
            device_id,
            known_peers,
            storage_dir,
            pairing_mode: false,
            blocked_peers,
        })
    }

    /// Async variant of [`Self::new`] for use inside async contexts.
    ///
    /// The sync version performs blocking file IO (`create_dir_all`,
    /// `read`, `write+fsync`, `whoami`/`icacls` on Windows) which must not
    /// run on a tokio worker thread. This version uses `tokio::fs`,
    /// `tokio::process` and `tokio::time::sleep` so the executor stays
    /// responsive during startup.
    pub async fn new_async(custom_path: Option<PathBuf>) -> Result<Self> {
        let storage_dir = if let Some(p) = custom_path {
            p
        } else {
            dirs::config_dir()
                .ok_or_else(|| {
                    ConnectedError::InitializationError("Could not find config dir".to_string())
                })?
                .join("connected")
        };

        if !tokio::fs::try_exists(&storage_dir).await.unwrap_or(false) {
            tokio::fs::create_dir_all(&storage_dir)
                .await
                .map_err(ConnectedError::Io)?;
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o700);
            if let Err(e) = tokio::fs::set_permissions(&storage_dir, perms).await {
                warn!("Failed to set storage directory permissions: {}", e);
            }
        }
        #[cfg(windows)]
        {
            restrict_path_to_current_user_async(&storage_dir).await;
        }

        let (cert, key, device_id) = Self::load_or_create_identity_async(&storage_dir).await?;
        let known_peers = Self::load_known_peers_async(&storage_dir).await?;

        let blocked_peers: std::collections::HashSet<String> = known_peers
            .peers
            .iter()
            .filter(|(_, p)| p.status == PeerStatus::Blocked)
            .map(|(fp, _)| fp.clone())
            .collect();

        Ok(Self {
            cert,
            key,
            device_id,
            known_peers,
            storage_dir,
            pairing_mode: false,
            blocked_peers,
        })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    /// Verify identity file permissions on load and warn if too permissive
    #[cfg(unix)]
    fn check_identity_permissions(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = std::fs::metadata(path) {
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                warn!(
                    "Identity file {:?} has overly permissive permissions ({:o}). \
                     Expected 0600 (owner-only). Consider running: chmod 600 {:?}",
                    path, mode, path
                );
            }
        }
    }

    /// On Windows the parent directory already has a restrictive ACL (set
    /// during KeyStore::new) which child files inherit, so there is nothing
    /// extra to verify per-file.
    #[cfg(not(unix))]
    fn check_identity_permissions(_path: &std::path::Path) {}

    /// Async variant of [`Self::check_identity_permissions`] for async
    /// contexts. Uses `tokio::fs::metadata` so the worker is not blocked.
    #[cfg(unix)]
    async fn check_identity_permissions_async(path: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(metadata) = tokio::fs::metadata(path).await {
            let mode = metadata.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                warn!(
                    "Identity file {:?} has overly permissive permissions ({:o}). \
                     Expected 0600 (owner-only). Consider running: chmod 600 {:?}",
                    path, mode, path
                );
            }
        }
    }

    /// On Windows there is nothing extra to verify per-file.
    #[cfg(not(unix))]
    async fn check_identity_permissions_async(_path: &std::path::Path) {}

    fn load_or_create_identity(
        storage_dir: &std::path::Path,
    ) -> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>, String)> {
        let identity_path = storage_dir.join("identity.json");

        if identity_path.exists() {
            return Self::load_identity_der(&identity_path);
        }

        info!("No identity found, generating new one...");
        let CertifiedKey { cert, signing_key } = generate_simple_self_signed(vec![
            "connected.local".to_string(),
            "localhost".to_string(),
        ])
        .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        let cert_der = cert.der().to_vec();
        let key_der = signing_key.serialize_der();
        let device_id = uuid::Uuid::new_v4().to_string();

        // Save
        let persisted = PersistedIdentityDer {
            cert_der: cert_der.clone(),
            key_der: key_der.clone(),
            device_id: device_id.clone(),
        };
        let data = serde_json::to_vec_pretty(&persisted)
            .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        // Atomic write: write to temp file, set permissions, then rename.
        // Uses a single file handle for write+fsync to avoid the AV race
        // condition on Windows where an antivirus may grab the file between
        // close and re-open (the main cause of "os error 5").
        let tmp_path = identity_path.with_extension("json.tmp");
        Self::write_and_sync_with_retry(&tmp_path, &data)?;

        // Restrict permissions to owner-only to protect the private key.
        // On Unix we must chmod explicitly because umask may leave the file
        // world-readable, unlike Windows' already set restrictive ACL.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            std::fs::set_permissions(&tmp_path, perms).map_err(ConnectedError::Io)?;
        }

        Self::rename_with_retry(&tmp_path, &identity_path)?;

        Ok((
            CertificateDer::from(cert_der),
            PrivatePkcs8KeyDer::from(key_der),
            device_id,
        ))
    }

    fn load_identity_der(
        path: &std::path::Path,
    ) -> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>, String)> {
        // Check permissions on existing identity file
        Self::check_identity_permissions(path);

        let data = std::fs::read(path).map_err(ConnectedError::Io)?;
        let mut persisted: PersistedIdentityDer = serde_json::from_slice(&data).map_err(|e| {
            ConnectedError::InitializationError(format!("Failed to parse identity: {}", e))
        })?;

        // Check if device_id was missing or empty (legacy file without the field).
        // The serde default now produces an empty string as a sentinel rather than
        // a random UUID, so we can detect the legacy case without double-parsing.
        let had_device_id = !persisted.device_id.is_empty();

        if !had_device_id {
            // Derive a *deterministic* id from the certificate so that repeated
            // loads (e.g. concurrent processes, or a crash before the save below)
            // always produce the same value.
            persisted.device_id = deterministic_device_id(&persisted.cert_der);
            info!(
                "Legacy identity file missing device_id, persisting deterministic id: {}",
                persisted.device_id
            );
            let updated_data = serde_json::to_vec_pretty(&persisted)
                .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

            // Atomic write: write+fsync to temp file using a single handle, then rename.
            // This prevents corruption if the process crashes mid-write.
            let tmp_path = path.with_extension("json.tmp");
            Self::write_and_sync_with_retry(&tmp_path, &updated_data)?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = std::fs::Permissions::from_mode(0o600);
                let _ = std::fs::set_permissions(&tmp_path, perms);
            }

            Self::rename_with_retry(&tmp_path, path)?;
        }

        Ok((
            CertificateDer::from(persisted.cert_der),
            PrivatePkcs8KeyDer::from(persisted.key_der),
            persisted.device_id,
        ))
    }

    fn load_known_peers(storage_dir: &std::path::Path) -> Result<KnownPeers> {
        let new_path = storage_dir.join("known_peers.json");

        if new_path.exists() {
            let data = std::fs::read(&new_path).map_err(ConnectedError::Io)?;
            match serde_json::from_slice(&data) {
                Ok(peers) => Ok(peers),
                Err(e) => {
                    warn!("Failed to parse known peers file: {}", e);
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let corrupt_path = storage_dir.join(format!("known_peers.corrupt.{}.json", ts));
                    if let Err(err) = std::fs::rename(&new_path, &corrupt_path) {
                        warn!(
                            "Failed to backup corrupt peers file to {}: {}",
                            corrupt_path.display(),
                            err
                        );
                    }
                    Ok(KnownPeers::default())
                }
            }
        } else {
            Ok(KnownPeers::default())
        }
    }

    fn save_peers(&self) -> Result<()> {
        let data = serde_json::to_vec_pretty(&self.known_peers)
            .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        // Atomic write — write to temp file, fsync, then rename over the target
        let final_path = self.storage_dir.join("known_peers.json");
        let tmp_path = self.storage_dir.join("known_peers.json.tmp");

        // Write + fsync using a single file handle to avoid the race condition
        // where antivirus / Windows Search indexer grabs the file between
        // close and re-open (the main cause of "os error 5" on Windows).
        Self::write_and_sync_with_retry(&tmp_path, &data)?;

        // Set owner-only permissions on the temp file before rename.
        // Needed for Unix, not needed for Windows since the parent directory
        // already has a restrictive ACL.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            if let Err(e) = std::fs::set_permissions(&tmp_path, perms) {
                warn!("Failed to set permissions on known_peers temp file: {}", e);
            }
        }

        Self::rename_with_retry(&tmp_path, &final_path)?;
        Ok(())
    }

    /// Async variant of [`Self::save_peers`] for future async callers.
    /// Currently peer mutations stay sync (via `save_peers_auto`) to preserve
    /// atomicity under the `parking_lot` write guard.
    #[allow(dead_code)]
    async fn save_peers_async(&self) -> Result<()> {
        let data = serde_json::to_vec_pretty(&self.known_peers)
            .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        let final_path = self.storage_dir.join("known_peers.json");
        let tmp_path = self.storage_dir.join("known_peers.json.tmp");

        Self::write_and_sync_with_retry_async(&tmp_path, &data).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            if let Err(e) = tokio::fs::set_permissions(&tmp_path, perms).await {
                warn!("Failed to set permissions on known_peers temp file: {}", e);
            }
        }

        Self::rename_with_retry_async(&tmp_path, &final_path).await?;
        Ok(())
    }

    /// Persist peers without blocking the tokio executor when possible.
    ///
    /// `trust_peer`/`block_peer`/etc. are sync APIs that may be called while
    /// holding a `parking_lot` write guard from either sync or async context.
    /// When called on a multi-thread tokio runtime, `block_in_place` lets the
    /// scheduler move other tasks to a backup thread while the small JSON
    /// write completes.
    fn save_peers_auto(&self) -> Result<()> {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
                tokio::task::block_in_place(|| self.save_peers())
            }
            _ => self.save_peers(),
        }
    }

    /// Async variant of [`Self::load_known_peers`].
    async fn load_known_peers_async(storage_dir: &std::path::Path) -> Result<KnownPeers> {
        let new_path = storage_dir.join("known_peers.json");

        if tokio::fs::try_exists(&new_path).await.unwrap_or(false) {
            let data = tokio::fs::read(&new_path)
                .await
                .map_err(ConnectedError::Io)?;
            match serde_json::from_slice(&data) {
                Ok(peers) => Ok(peers),
                Err(e) => {
                    warn!("Failed to parse known peers file: {}", e);
                    let ts = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs();
                    let corrupt_path = storage_dir.join(format!("known_peers.corrupt.{}.json", ts));
                    if let Err(err) = tokio::fs::rename(&new_path, &corrupt_path).await {
                        warn!(
                            "Failed to backup corrupt peers file to {}: {}",
                            corrupt_path.display(),
                            err
                        );
                    }
                    Ok(KnownPeers::default())
                }
            }
        } else {
            Ok(KnownPeers::default())
        }
    }

    /// Async variant of [`Self::load_or_create_identity`].
    async fn load_or_create_identity_async(
        storage_dir: &std::path::Path,
    ) -> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>, String)> {
        let identity_path = storage_dir.join("identity.json");

        if tokio::fs::try_exists(&identity_path).await.unwrap_or(false) {
            return Self::load_identity_der_async(&identity_path).await;
        }

        info!("No identity found, generating new one...");
        // Key generation is CPU-bound; run off the worker.
        let CertifiedKey { cert, signing_key } = tokio::task::spawn_blocking(|| {
            generate_simple_self_signed(vec![
                "connected.local".to_string(),
                "localhost".to_string(),
            ])
        })
        .await
        .map_err(|e| ConnectedError::InitializationError(e.to_string()))?
        .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        let cert_der = cert.der().to_vec();
        let key_der = signing_key.serialize_der();
        let device_id = uuid::Uuid::new_v4().to_string();

        let persisted = PersistedIdentityDer {
            cert_der: cert_der.clone(),
            key_der: key_der.clone(),
            device_id: device_id.clone(),
        };
        let data = serde_json::to_vec_pretty(&persisted)
            .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

        let tmp_path = identity_path.with_extension("json.tmp");
        Self::write_and_sync_with_retry_async(&tmp_path, &data).await?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let perms = std::fs::Permissions::from_mode(0o600);
            tokio::fs::set_permissions(&tmp_path, perms)
                .await
                .map_err(ConnectedError::Io)?;
        }

        Self::rename_with_retry_async(&tmp_path, &identity_path).await?;

        Ok((
            CertificateDer::from(cert_der),
            PrivatePkcs8KeyDer::from(key_der),
            device_id,
        ))
    }

    /// Async variant of [`Self::load_identity_der`].
    async fn load_identity_der_async(
        path: &std::path::Path,
    ) -> Result<(CertificateDer<'static>, PrivatePkcs8KeyDer<'static>, String)> {
        Self::check_identity_permissions_async(path).await;

        let data = tokio::fs::read(path).await.map_err(ConnectedError::Io)?;
        let mut persisted: PersistedIdentityDer = serde_json::from_slice(&data).map_err(|e| {
            ConnectedError::InitializationError(format!("Failed to parse identity: {}", e))
        })?;

        let had_device_id = !persisted.device_id.is_empty();

        if !had_device_id {
            persisted.device_id = deterministic_device_id(&persisted.cert_der);
            info!(
                "Legacy identity file missing device_id, persisting deterministic id: {}",
                persisted.device_id
            );
            let updated_data = serde_json::to_vec_pretty(&persisted)
                .map_err(|e| ConnectedError::InitializationError(e.to_string()))?;

            let tmp_path = path.with_extension("json.tmp");
            Self::write_and_sync_with_retry_async(&tmp_path, &updated_data).await?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let perms = std::fs::Permissions::from_mode(0o600);
                let _ = tokio::fs::set_permissions(&tmp_path, perms).await;
            }

            Self::rename_with_retry_async(&tmp_path, path).await?;
        }

        Ok((
            CertificateDer::from(persisted.cert_der),
            PrivatePkcs8KeyDer::from(persisted.key_der),
            persisted.device_id,
        ))
    }

    /// Write `data` to `path` and fsync it using a **single file handle**,
    /// retrying on transient Windows errors.
    ///
    /// By creating the file, writing, and calling `sync_all()` on the same
    /// handle we avoid the race condition where antivirus / Windows Search
    /// indexer grabs an exclusive lock on the newly-created file between
    /// close and re-open.
    fn write_and_sync_with_retry(path: &std::path::Path, data: &[u8]) -> Result<()> {
        const MAX_RETRIES: u32 = 5;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            let result = Self::do_write_and_sync(path, data);
            match result {
                Ok(()) => return Ok(()),
                Err(e) if is_transient_io_error(&e) && attempt < MAX_RETRIES => {
                    warn!(
                        "Transient write+sync error on {:?} (attempt {}/{}): {}",
                        path,
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                    std::thread::sleep(RETRY_DELAY * (attempt + 1));
                    last_err = Some(e);
                }
                Err(e) => return Err(ConnectedError::Io(e)),
            }
        }
        Err(ConnectedError::Io(last_err.unwrap_or_else(|| {
            std::io::Error::other("write+sync retry exhausted without an underlying error")
        })))
    }

    /// Create a file, write data, and fsync — all on a single handle.
    fn do_write_and_sync(
        path: &std::path::Path,
        data: &[u8],
    ) -> std::result::Result<(), std::io::Error> {
        use std::io::Write;
        let mut file = std::fs::File::create(path)?;
        file.write_all(data)?;
        file.sync_all()?;
        Ok(())
    }

    /// Async variant of [`Self::do_write_and_sync`] for use inside async
    /// contexts. Uses `tokio::fs` so the executor thread is not blocked
    /// while the OS completes the write.
    async fn do_write_and_sync_async(
        path: &std::path::Path,
        data: &[u8],
    ) -> std::result::Result<(), std::io::Error> {
        let mut file = tokio::fs::File::create(path).await?;
        file.write_all(data).await?;
        file.sync_all().await?;
        Ok(())
    }

    /// Async variant of [`Self::write_and_sync_with_retry`] for use inside
    /// async contexts. Yields via `tokio::time::sleep` between retries
    /// instead of blocking the tokio worker with `std::thread::sleep`.
    async fn write_and_sync_with_retry_async(path: &std::path::Path, data: &[u8]) -> Result<()> {
        const MAX_RETRIES: u32 = 5;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            match Self::do_write_and_sync_async(path, data).await {
                Ok(()) => return Ok(()),
                Err(e) if is_transient_io_error(&e) && attempt < MAX_RETRIES => {
                    warn!(
                        "Transient write+sync error on {:?} (attempt {}/{}): {}",
                        path,
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                    tokio::time::sleep(RETRY_DELAY * (attempt + 1)).await;
                    last_err = Some(e);
                }
                Err(e) => return Err(ConnectedError::Io(e)),
            }
        }
        Err(ConnectedError::Io(last_err.unwrap_or_else(|| {
            std::io::Error::other("write+sync retry exhausted without an underlying error")
        })))
    }

    /// Rename `from` to `to`, retrying on transient Windows errors.
    fn rename_with_retry(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
        const MAX_RETRIES: u32 = 5;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            match Self::replace_file(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if is_transient_io_error(&e) && attempt < MAX_RETRIES => {
                    warn!(
                        "Transient rename error {:?} -> {:?} (attempt {}/{}): {}",
                        from,
                        to,
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                    std::thread::sleep(RETRY_DELAY * (attempt + 1));
                    last_err = Some(e);
                }
                Err(e) => return Err(ConnectedError::Io(e)),
            }
        }
        Err(ConnectedError::Io(last_err.unwrap_or_else(|| {
            std::io::Error::other("rename retry exhausted without an underlying error")
        })))
    }

    /// Async variant of [`Self::rename_with_retry`] for async contexts.
    /// Uses `tokio::time::sleep` between retries and `tokio::fs::rename`
    /// on non-Windows (Windows keeps `MoveFileExW` via `spawn_blocking`
    /// since there is no async equivalent).
    async fn rename_with_retry_async(from: &std::path::Path, to: &std::path::Path) -> Result<()> {
        const MAX_RETRIES: u32 = 5;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

        let mut last_err = None;
        for attempt in 0..=MAX_RETRIES {
            let res = Self::replace_file_async(from, to).await;
            match res {
                Ok(()) => return Ok(()),
                Err(e) if is_transient_io_error(&e) && attempt < MAX_RETRIES => {
                    warn!(
                        "Transient rename error {:?} -> {:?} (attempt {}/{}): {}",
                        from,
                        to,
                        attempt + 1,
                        MAX_RETRIES,
                        e
                    );
                    tokio::time::sleep(RETRY_DELAY * (attempt + 1)).await;
                    last_err = Some(e);
                }
                Err(e) => return Err(ConnectedError::Io(e)),
            }
        }
        Err(ConnectedError::Io(last_err.unwrap_or_else(|| {
            std::io::Error::other("rename retry exhausted without an underlying error")
        })))
    }

    /// Async file replacement. Unix uses `tokio::fs::rename`; Windows runs
    /// the `MoveFileExW` call in `spawn_blocking` so the worker is not
    /// blocked on the syscall / AV filter.
    async fn replace_file_async(
        from: &std::path::Path,
        to: &std::path::Path,
    ) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            let from = from.to_path_buf();
            let to = to.to_path_buf();
            tokio::task::spawn_blocking(move || Self::replace_file(&from, &to))
                .await
                .map_err(std::io::Error::other)?
        }
        #[cfg(not(windows))]
        {
            tokio::fs::rename(from, to).await
        }
    }

    #[allow(unsafe_code)]
    fn replace_file(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            let from_wide: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
            let to_wide: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe {
                MoveFileExW(
                    PCWSTR(from_wide.as_ptr()),
                    PCWSTR(to_wide.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
            }
            .map_err(std::io::Error::from)
        }

        #[cfg(not(windows))]
        {
            std::fs::rename(from, to)
        }
    }

    pub fn trust_peer(
        &mut self,
        fingerprint: String,
        device_id: Option<String>,
        name: Option<String>,
    ) -> Result<()> {
        let last_seen = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        // Merge instead of overwrite: callers that only know the fingerprint
        // (device_id/name = None) must not erase previously stored metadata.
        let entry = self
            .known_peers
            .peers
            .entry(fingerprint.clone())
            .or_insert_with(|| PeerInfo {
                fingerprint,
                status: PeerStatus::Unpaired,
                device_id: None,
                name: None,
                last_seen,
            });
        entry.status = PeerStatus::Trusted;
        entry.last_seen = last_seen;
        if device_id.is_some() {
            entry.device_id = device_id;
        }
        if name.is_some() {
            entry.name = name;
        }
        self.save_peers_auto()
    }

    /// Unpair a peer - removes trust but keeps record to prevent auto-re-pairing.
    /// The peer will need to go through pairing request flow again.
    pub fn unpair_peer(&mut self, fingerprint: String) -> Result<()> {
        if let Some(peer) = self.known_peers.peers.get_mut(&fingerprint) {
            peer.status = PeerStatus::Unpaired;
            peer.last_seen = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
        } else {
            // If not known, add as unpaired to prevent auto-trust
            self.known_peers.peers.insert(
                fingerprint.clone(),
                PeerInfo {
                    fingerprint,
                    status: PeerStatus::Unpaired,
                    device_id: None,
                    name: None,
                    last_seen: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                },
            );
        }
        self.save_peers_auto()
    }

    /// Remove peer completely from known peers list
    /// This allows re-pairing without any restrictions
    pub fn remove_peer(&mut self, fingerprint: &str) -> Result<()> {
        if self.known_peers.peers.remove(fingerprint).is_some() {
            self.save_peers_auto()
        } else {
            Ok(())
        }
    }

    /// Remove peer by device_id
    pub fn remove_peer_by_id(&mut self, device_id: &str) -> Result<()> {
        let fingerprint = self
            .known_peers
            .peers
            .values()
            .find(|p| p.device_id.as_deref() == Some(device_id))
            .map(|p| p.fingerprint.clone());

        if let Some(fp) = fingerprint {
            self.remove_peer(&fp)
        } else {
            Ok(())
        }
    }

    /// Block a peer - reject all connections and data exchange at TLS level
    pub fn block_peer(&mut self, fingerprint: String) -> Result<()> {
        if let Some(peer) = self.known_peers.peers.get_mut(&fingerprint) {
            peer.status = PeerStatus::Blocked;
            peer.last_seen = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
        } else {
            self.known_peers.peers.insert(
                fingerprint.clone(),
                PeerInfo {
                    fingerprint: fingerprint.clone(),
                    status: PeerStatus::Blocked,
                    device_id: None,
                    name: None,
                    last_seen: std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_secs(),
                },
            );
        }
        self.blocked_peers.insert(fingerprint);
        self.save_peers_auto()
    }

    /// Unblock a peer - removes blocked status (reverts to unpaired, requiring re-pairing)
    pub fn unblock_peer(&mut self, fingerprint: String) -> Result<()> {
        self.blocked_peers.remove(&fingerprint);
        if let Some(peer) = self.known_peers.peers.get_mut(&fingerprint) {
            peer.status = PeerStatus::Unpaired;
            peer.last_seen = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            self.save_peers_auto()
        } else {
            Ok(())
        }
    }

    /// Check if a peer is blocked (fast lookup for TLS-level enforcement)
    pub fn is_blocked(&self, fingerprint: &str) -> bool {
        self.blocked_peers.contains(fingerprint)
    }

    pub fn get_cert(&self) -> CertificateDer<'static> {
        self.cert.clone()
    }

    pub fn get_key(&self) -> PrivatePkcs8KeyDer<'static> {
        self.key.clone_key()
    }

    pub fn is_trusted(&self, fingerprint: &str) -> bool {
        if let Some(peer) = self.known_peers.peers.get(fingerprint) {
            return peer.status == PeerStatus::Trusted;
        }
        false
    }

    pub fn is_unpaired(&self, fingerprint: &str) -> bool {
        if let Some(peer) = self.known_peers.peers.get(fingerprint) {
            return peer.status == PeerStatus::Unpaired;
        }
        false
    }

    pub fn get_blocked_peers(&self) -> Vec<PeerInfo> {
        self.known_peers
            .peers
            .values()
            .filter(|p| p.status == PeerStatus::Blocked)
            .cloned()
            .collect()
    }

    /// Check if peer should trigger a pairing request (unknown or unpaired)
    pub fn needs_pairing_request(&self, fingerprint: &str) -> bool {
        match self.known_peers.peers.get(fingerprint) {
            None => true, // Unknown peer
            Some(peer) => peer.status == PeerStatus::Unpaired,
        }
    }

    pub fn get_peer_info(&self, fingerprint: &str) -> Option<PeerInfo> {
        self.known_peers.peers.get(fingerprint).cloned()
    }

    pub fn get_peer_name(&self, fingerprint: &str) -> Option<String> {
        self.known_peers
            .peers
            .get(fingerprint)
            .and_then(|p| p.name.clone())
    }

    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&self.cert);
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>()
    }

    // Pairing Mode Controls
    pub fn set_pairing_mode(&mut self, enabled: bool) {
        self.pairing_mode = enabled;
        info!("Pairing mode set to: {}", enabled);
    }

    pub fn is_pairing_mode(&self) -> bool {
        self.pairing_mode
    }

    pub fn get_trusted_peers(&self) -> Vec<PeerInfo> {
        self.known_peers
            .peers
            .values()
            .filter(|p| p.status == PeerStatus::Trusted)
            .cloned()
            .collect()
    }

    pub fn get_all_known_peers(&self) -> Vec<PeerInfo> {
        self.known_peers.peers.values().cloned().collect()
    }

    /// Distinct fingerprints of every known peer that claims `device_id`.
    ///
    /// A known peer is an authenticated identity whether its current status is
    /// `Trusted`, `Unpaired`, or `Blocked`: the user has seen and approved (or
    /// explicitly rejected) this certificate before, and the stored
    /// fingerprint is the only binding between the public `device_id` and the
    /// peer's TLS identity.
    ///
    /// An empty result means the id is genuinely new. More than one result
    /// means the id is ambiguous and callers must fail closed rather than pick
    /// an arbitrary certificate.
    pub fn known_fingerprints_for_device_id(&self, device_id: &str) -> Vec<String> {
        let mut fingerprints: Vec<String> = self
            .known_peers
            .peers
            .values()
            .filter(|peer| peer.device_id.as_deref() == Some(device_id))
            .map(|peer| peer.fingerprint.clone())
            .collect();
        fingerprints.sort();
        fingerprints.dedup();
        fingerprints
    }
}

#[derive(Serialize, Deserialize)]
struct PersistedIdentityDer {
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    /// Legacy identity files may lack this field.  The serde default produces an
    /// empty string as a sentinel; `load_identity_der` then generates a
    /// *deterministic* ID from the certificate hash and persists it.
    ///
    /// Previous code used `uuid::Uuid::new_v4()` here, which meant every
    /// deserialization of a legacy file produced a *different* random ID — a
    /// correctness bug if the save-back ever failed or if the file was read
    /// concurrently.
    #[serde(default)]
    device_id: String,
}

/// Derive a stable, deterministic device-id from the certificate DER bytes.
/// Uses UUID v5 (SHA-1 namespace hash) so the same certificate always yields
/// the same id, even across multiple deserializations before the value is
/// persisted.
fn deterministic_device_id(cert_der: &[u8]) -> String {
    // Use the UUID DNS namespace as a convenient, well-known namespace UUID.
    let namespace = uuid::Uuid::NAMESPACE_DNS;
    uuid::Uuid::new_v5(&namespace, cert_der).to_string()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn replace_file_reports_retryable_win32_error_when_destination_is_locked() {
        let dir = std::env::temp_dir().join(format!(
            "connected-security-replace-file-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("identity.json.tmp");
        let to = dir.join("identity.json");
        std::fs::write(&from, "new").unwrap();
        std::fs::write(&to, "old").unwrap();

        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&to)
            .unwrap();
        let err = KeyStore::replace_file(&from, &to).expect_err("locked destination should fail");
        assert!(
            is_transient_io_error(&err),
            "expected retryable Win32 error, got {:?}",
            err
        );
        drop(lock);

        KeyStore::replace_file(&from, &to).expect("unlocked destination should be replaced");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
