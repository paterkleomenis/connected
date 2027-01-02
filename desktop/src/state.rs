use connected_core::error::is_transient_io_error;
use connected_core::filesystem::FsEntry;
use connected_core::telephony::{CallLogEntry, Contact, Conversation, SmsMessage};
use connected_core::{
    Device, DeviceCapabilities, DeviceCapability, DeviceRole, MediaState, UpdateInfo,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;
use std::panic::Location;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
#[cfg(windows)]
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
#[cfg(windows)]
use windows::core::PCWSTR;

/// Counter for tracking poison recovery events (useful for telemetry/debugging)
static POISON_RECOVERY_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Extension trait for `Mutex` that handles poisoning gracefully.
///
/// When a thread panics while holding a `std::sync::Mutex`, the lock becomes
/// "poisoned" and all subsequent `lock()` calls return `Err`.  Without
/// recovery this causes a cascade of panics across every thread that touches
/// the same mutex.
///
/// **Debug builds:** panic immediately so the root-cause bug surfaces early.
/// **Release builds:** recover the inner data and continue.  The data may be
/// in an inconsistent state, so the recovery counter should be monitored.
///
/// All methods are annotated with `#[track_caller]` so the log messages
/// report the *caller's* source location rather than this trait impl.
pub trait LockOrRecover<T> {
    fn lock_or_recover(&self) -> std::sync::MutexGuard<'_, T>;
}

impl<T> LockOrRecover<T> for Mutex<T> {
    #[track_caller]
    fn lock_or_recover(&self) -> std::sync::MutexGuard<'_, T> {
        match self.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                // A thread panicked while holding the lock.
                // This indicates a serious bug — data may be inconsistent.
                let count = POISON_RECOVERY_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
                let caller = Location::caller();

                tracing::error!(
                    "Mutex was poisoned (recovery #{count})! A panic occurred while \
                     holding the lock. Data may be inconsistent. \
                     Caller: {file}:{line}",
                    count = count,
                    file = caller.file(),
                    line = caller.line(),
                );

                // In debug builds, fail loudly to surface the bug early.
                #[cfg(debug_assertions)]
                {
                    let _ = poisoned;
                    tracing::error!("Backtrace: {:?}", std::backtrace::Backtrace::capture());
                    panic!(
                        "Mutex poisoned at {}:{} — failing in debug mode to surface the \
                         underlying bug (recovery #{})",
                        caller.file(),
                        caller.line(),
                        count,
                    );
                }

                // In release builds, recover to prevent cascading panics.
                #[cfg(not(debug_assertions))]
                {
                    tracing::warn!(
                        "Recovering from poisoned mutex in release mode (recovery #{count}, \
                         caller: {file}:{line}). Application state may be inconsistent.",
                        count = count,
                        file = caller.file(),
                        line = caller.line(),
                    );
                    poisoned.into_inner()
                }
            }
        }
    }
}

// ============================================================================
// Persistent Settings
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeModeSetting {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub clipboard_sync_enabled: bool,
    pub media_enabled: bool,
    pub remote_commands_enabled: bool,
    /// Accept keyboard/pointer input from paired phones.
    pub remote_input_enabled: bool,
    /// xdg-desktop-portal restore token for the remote-input session. The
    /// portal refuses to remember approval without this, which would prompt on
    /// every launch.
    pub remote_input_restore_token: Option<String>,
    pub auto_sync_messages: bool,
    pub auto_sync_calls: bool,
    pub auto_sync_contacts: bool,
    pub notifications_enabled: bool,
    pub show_tray_icon: bool,
    pub autostart_enabled: bool,
    pub pairing_mode_enabled: bool,
    /// The user dismissed the Windows Firewall setup prompt with "Not now".
    /// Remembered so we don't nag on every launch; setup stays available in
    /// Settings instead.
    pub firewall_prompt_dismissed: bool,
    pub theme_mode: ThemeModeSetting,
    /// Native window blur (GNOME 51+ Wayland). Harmless elsewhere.
    pub blur_enabled: bool,
    /// 0-100: how much of the blurred background shows through.
    pub blur_strength: u8,
    pub device_name: Option<String>,
    pub saved_devices: HashMap<String, SavedDeviceInfo>,
    pub download_directory: Option<String>,
    pub shared_folder: Option<String>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            clipboard_sync_enabled: true,
            media_enabled: true,
            remote_commands_enabled: false,
            remote_input_enabled: false,
            remote_input_restore_token: None,
            auto_sync_messages: true,
            auto_sync_calls: true,
            auto_sync_contacts: true,
            notifications_enabled: true,
            show_tray_icon: true,
            autostart_enabled: false,
            // Discoverability is opt-out but must PERSIST: silently re-enabling
            // it on every launch defeated the user's security choice.
            pairing_mode_enabled: true,
            firewall_prompt_dismissed: false,
            theme_mode: ThemeModeSetting::System,
            blur_enabled: true,
            // Readable frosted glass that still shows the blurred backdrop.
            blur_strength: 40,
            device_name: None,
            saved_devices: HashMap::new(),
            download_directory: None,
            shared_folder: None,
        }
    }
}

static APP_SETTINGS: OnceLock<Arc<Mutex<AppSettings>>> = OnceLock::new();

static RUNTIME_MODE: OnceLock<connected_core::mode::AppMode> = OnceLock::new();
static MODE_BLOCKED_REASON: OnceLock<String> = OnceLock::new();

pub fn set_runtime_mode(mode: connected_core::mode::AppMode) {
    let _ = RUNTIME_MODE.set(mode);
}

pub fn runtime_mode() -> connected_core::mode::AppMode {
    RUNTIME_MODE
        .get()
        .copied()
        .unwrap_or(connected_core::mode::AppMode::Desktop)
}

#[cfg(target_os = "linux")]
pub fn set_mode_blocked_reason(reason: Option<String>) {
    if let Some(reason) = reason {
        let _ = MODE_BLOCKED_REASON.set(reason);
    }
}

pub fn mode_blocked_reason() -> Option<&'static str> {
    MODE_BLOCKED_REASON.get().map(String::as_str)
}

fn get_settings_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("connected")
        .join("settings.json")
}

/// Retry an I/O operation up to 5 times on transient Windows errors, with
/// linear back-off (150ms, 300ms, 450ms, 600ms, 750ms).
///
/// On non-Windows platforms the transient error codes (5, 32) never occur,
/// so the retry logic is effectively a no-op pass-through.
fn retry_io<F>(mut op: F) -> std::io::Result<()>
where
    F: FnMut() -> std::io::Result<()>,
{
    const MAX_RETRIES: u32 = 5;
    const BASE_DELAY: std::time::Duration = std::time::Duration::from_millis(150);

    let mut last_err = None;
    for attempt in 0..=MAX_RETRIES {
        match op() {
            Ok(()) => return Ok(()),
            Err(e) if is_transient_io_error(&e) && attempt < MAX_RETRIES => {
                tracing::warn!(
                    "Transient I/O error (attempt {}/{}): {}",
                    attempt + 1,
                    MAX_RETRIES,
                    e
                );
                std::thread::sleep(BASE_DELAY * (attempt + 1));
                last_err = Some(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::other("I/O retry exhausted without an underlying error")
    }))
}

/// Replace a file atomically on every supported platform.
///
/// `std::fs::rename` replaces an existing destination on Unix, but normally
/// fails with `ERROR_ALREADY_EXISTS` on Windows. `MoveFileExW` provides the
/// equivalent replace semantics there and also asks Windows to flush the
/// metadata update.
#[allow(unsafe_code)]
fn replace_file(tmp_path: &std::path::Path, path: &std::path::Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let from: Vec<u16> = tmp_path.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        }
        .map_err(std::io::Error::from)
    }

    #[cfg(not(windows))]
    {
        fs::rename(tmp_path, path)
    }
}

pub fn load_settings() -> AppSettings {
    let path = get_settings_path();
    if path.exists() {
        match fs::read_to_string(&path) {
            Ok(contents) => match serde_json::from_str(&contents) {
                Ok(settings) => return settings,
                Err(e) => {
                    // Back up the corrupt file instead of silently overwriting it
                    // on next save — losing paired-device names/preferences with no
                    // trace made recovery impossible.
                    tracing::error!(
                        "Corrupt settings file ({}); backing up and resetting to defaults",
                        e
                    );
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    let backup = path.with_extension(format!("json.corrupt.{}", ts));
                    if let Err(be) = fs::rename(&path, &backup) {
                        tracing::warn!("Failed to back up corrupt settings file: {}", be);
                    }
                }
            },
            Err(e) => tracing::warn!("Failed to read settings file: {}", e),
        }
    }
    AppSettings::default()
}

pub fn save_settings(settings: &AppSettings) {
    let path = get_settings_path();
    if let Some(parent) = path.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        tracing::error!("Failed to create settings directory: {}", e);
        return;
    }
    let json = match serde_json::to_string_pretty(settings) {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("Failed to serialize settings: {}", e);
            return;
        }
    };

    // Atomic write: write to temp file, set permissions, then rename.
    // This prevents a half-written settings file if the process crashes mid-write.
    //
    // We intentionally skip fsync for settings: it is non-critical data and
    // the atomic rename already provides crash consistency (either the old or
    // the new version survives).
    let tmp_path = path.with_extension("json.tmp");
    if let Err(e) = retry_io(|| fs::write(&tmp_path, &json)) {
        tracing::error!("Failed to write settings temp file: {}", e);
        return;
    }

    // Restrict permissions to owner-only (0600) to protect settings data.
    // On Windows the parent directory already has a restrictive ACL.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        if let Err(e) = fs::set_permissions(&tmp_path, perms) {
            tracing::warn!("Failed to set permissions on settings temp file: {}", e);
        }
    }

    if let Err(e) = retry_io(|| replace_file(&tmp_path, &path)) {
        tracing::error!("Failed to rename settings temp file: {}", e);
    }
}

pub fn get_app_settings() -> &'static Arc<Mutex<AppSettings>> {
    APP_SETTINGS.get_or_init(|| Arc::new(Mutex::new(load_settings())))
}

/// Serializes settings-file writers so concurrent updates cannot interleave.
static SETTINGS_SAVE_LOCK: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
static SETTINGS_SAVE_PENDING: AtomicBool = AtomicBool::new(false);
static SETTINGS_SAVE_GENERATION: AtomicU64 = AtomicU64::new(0);

pub fn update_setting<F: FnOnce(&mut AppSettings)>(f: F) {
    let settings = get_app_settings();
    // Apply the mutation under the state lock, then hand the file write to a
    // background thread:
    //   1. retry sleeps (up to ~3.75s on Windows AV contention) never block
    //      the caller — previously this froze the UI/render thread;
    //   2. re-snapshotting *at write time* under the save lock means the file
    //      always contains ALL applied changes, fixing the lost-update race
    //      where two concurrent toggles each wrote stale full snapshots.
    {
        let mut guard = settings.lock_or_recover();
        f(&mut guard);
    }
    SETTINGS_SAVE_GENERATION.fetch_add(1, Ordering::AcqRel);

    // Coalesce bursts of setting changes into one writer thread. The previous
    // implementation created one OS thread per UI update, which could create
    // hundreds of threads while a control was being dragged or toggled.
    if SETTINGS_SAVE_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }

    let save_lock = SETTINGS_SAVE_LOCK.get_or_init(|| Arc::new(Mutex::new(())));
    std::thread::spawn(move || {
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let generation = SETTINGS_SAVE_GENERATION.load(Ordering::Acquire);
            let latest = get_app_settings().lock_or_recover().clone();
            let _guard = save_lock.lock_or_recover();
            save_settings(&latest);
            drop(_guard);

            if SETTINGS_SAVE_GENERATION.load(Ordering::Acquire) == generation {
                SETTINGS_SAVE_PENDING.store(false, Ordering::Release);
                // Close the race where an update arrives immediately after the
                // equality check: either that updater starts a new worker, or this
                // worker claims the pending state and performs another save.
                if SETTINGS_SAVE_GENERATION.load(Ordering::Acquire) != generation
                    && !SETTINGS_SAVE_PENDING.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                break;
            }
        }
    });
}

/// Persist the latest in-memory settings before application shutdown.
pub fn flush_settings() {
    let save_lock = SETTINGS_SAVE_LOCK.get_or_init(|| Arc::new(Mutex::new(())));
    let _guard = save_lock.lock_or_recover();
    let latest = get_app_settings().lock_or_recover().clone();
    save_settings(&latest);
}

/// Set once the controller has finished shutdown cleanup (transfer
/// cancellation + settings flush) so `quit_application` can exit
/// deterministically instead of sleeping a fixed duration and hoping.
static SHUTDOWN_COMPLETE: AtomicBool = AtomicBool::new(false);

pub fn shutdown_complete() -> &'static AtomicBool {
    &SHUTDOWN_COMPLETE
}

pub fn mark_shutdown_complete() {
    SHUTDOWN_COMPLETE.store(true, Ordering::Release);
}

pub fn get_saved_devices_setting() -> HashMap<String, SavedDeviceInfo> {
    get_app_settings().lock_or_recover().saved_devices.clone()
}

pub fn save_device_to_settings(device_id: String, info: SavedDeviceInfo) {
    update_setting(|s| {
        s.saved_devices.insert(device_id, info);
    });
}

pub fn remove_device_from_settings(device_id: &str) {
    update_setting(|s| {
        s.saved_devices.remove(device_id);
    });
}

// ============================================================================
// Data Models
// ============================================================================

use connected_core::DeviceType;

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub device_type: DeviceType,
    pub role: DeviceRole,
    pub capabilities: DeviceCapabilities,
    pub is_trusted: bool,
    pub is_pending: bool,
}

impl DeviceInfo {
    pub fn supports(&self, capability: DeviceCapability) -> bool {
        self.capabilities.contains(capability)
    }
}

impl From<Device> for DeviceInfo {
    fn from(d: Device) -> Self {
        Self {
            id: d.id,
            name: d.name,
            ip: d.ip.to_string(),
            port: d.port,
            device_type: d.device_type,
            role: d.role,
            capabilities: d.capabilities,
            is_trusted: false,
            is_pending: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransferStatus {
    Idle,
    Pending {
        transfer_id: String,
        filename: String,
        from_device: String,
    },
    Starting {
        filename: String,
    },
    InProgress {
        filename: String,
        percent: f32,
    },
    Completed {
        filename: String,
    },
    Failed {
        error: String,
    },
    Cancelled {
        filename: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub id: u64,
    pub title: String,
    pub message: String,
    pub icon: &'static str,
    pub timestamp: std::time::Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PairingRequest {
    pub fingerprint: String,
    pub device_name: String,
    pub device_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileTransferRequest {
    pub id: String,
    pub filename: String,
    pub size: u64,
    pub from_device: String,
    pub from_fingerprint: String,
    pub timestamp: std::time::Instant,
}

// ============================================================================
// Global Stores
// ============================================================================

static DEVICES: OnceLock<Arc<Mutex<HashMap<String, DeviceInfo>>>> = OnceLock::new();
static ACTION_TX: OnceLock<tokio::sync::mpsc::UnboundedSender<crate::controller::AppAction>> =
    OnceLock::new();
/// Wakes the UI poller immediately when remote state changes, so event-driven
/// updates (pairing requests, notifications, transfer requests) don't wait for
/// the next periodic poll tick.
static UI_WAKE: OnceLock<tokio::sync::Notify> = OnceLock::new();

pub fn ui_wake() -> &'static tokio::sync::Notify {
    UI_WAKE.get_or_init(tokio::sync::Notify::new)
}

pub fn notify_ui_state_changed() {
    ui_wake().notify_one();
}

pub fn set_action_tx(tx: tokio::sync::mpsc::UnboundedSender<crate::controller::AppAction>) {
    let _ = ACTION_TX.set(tx);
}

pub fn send_action(action: crate::controller::AppAction) {
    if let Some(tx) = ACTION_TX.get() {
        let _ = tx.send(action);
    }
}
static SELECTED_DEVICE: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();
static TRANSFER_STATUS: OnceLock<Arc<Mutex<TransferStatus>>> = OnceLock::new();
/// Track the current active outgoing file transfer ID (for cancellation).
static ACTIVE_OUTGOING_TRANSFER_ID: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();
/// Track the current active incoming file transfer ID (for cancellation).
static ACTIVE_INCOMING_TRANSFER_ID: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();
static NOTIFICATIONS: OnceLock<Arc<Mutex<Vec<Notification>>>> = OnceLock::new();
static NOTIFICATION_COUNTER: OnceLock<Arc<Mutex<u64>>> = OnceLock::new();
static LAST_CLIPBOARD: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static LAST_REMOTE_UPDATE: OnceLock<Arc<Mutex<std::time::Instant>>> = OnceLock::new();
/// Stores the actual content of the last clipboard received from a remote device.
/// Used to prevent echo loops where we'd re-broadcast clipboard content we just received.
static LAST_REMOTE_CLIPBOARD_CONTENT: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static PAIRING_REQUESTS: OnceLock<Arc<Mutex<Vec<PairingRequest>>>> = OnceLock::new();
static PENDING_PAIRINGS: OnceLock<Arc<Mutex<HashSet<String>>>> = OnceLock::new();
static FILE_TRANSFER_REQUESTS: OnceLock<Arc<Mutex<HashMap<String, FileTransferRequest>>>> =
    OnceLock::new();
static TRANSFER_FILE_PATHS: OnceLock<Arc<Mutex<HashMap<String, std::path::PathBuf>>>> =
    OnceLock::new();
static REMOTE_FILES: OnceLock<Arc<Mutex<Option<Vec<FsEntry>>>>> = OnceLock::new();
static REMOTE_PATH: OnceLock<Arc<Mutex<String>>> = OnceLock::new();
static REMOTE_FILES_UPDATE: OnceLock<Arc<Mutex<std::time::Instant>>> = OnceLock::new();
static REMOTE_SEARCH: OnceLock<Arc<Mutex<RemoteSearchState>>> = OnceLock::new();
static REMOTE_SEARCH_UPDATE: OnceLock<Arc<Mutex<std::time::Instant>>> = OnceLock::new();
static MEDIA_ENABLED: OnceLock<Arc<Mutex<bool>>> = OnceLock::new();
static PAIRING_MODE: OnceLock<Arc<Mutex<bool>>> = OnceLock::new();
static CURRENT_MEDIA: OnceLock<Arc<Mutex<Option<RemoteMedia>>>> = OnceLock::new();
static LAST_REMOTE_MEDIA_DEVICE_ID: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();
static THUMBNAILS: OnceLock<ThumbnailsMap> = OnceLock::new();
static THUMBNAILS_UPDATE: OnceLock<Arc<Mutex<std::time::Instant>>> = OnceLock::new();
static UPDATE_INFO: OnceLock<Arc<Mutex<Option<UpdateInfo>>>> = OnceLock::new();
static DISCOVERY_ACTIVE: OnceLock<Arc<Mutex<bool>>> = OnceLock::new();

type ThumbnailsMap = Arc<Mutex<HashMap<String, Vec<u8>>>>;
type MessagesMap = Arc<Mutex<HashMap<String, Vec<SmsMessage>>>>;

// Telephony state
static PHONE_CONTACTS: OnceLock<Arc<Mutex<Vec<Contact>>>> = OnceLock::new();
static PHONE_CONVERSATIONS: OnceLock<Arc<Mutex<Vec<Conversation>>>> = OnceLock::new();
static PHONE_MESSAGES: OnceLock<MessagesMap> = OnceLock::new();
static PHONE_CALL_LOG: OnceLock<Arc<Mutex<Vec<CallLogEntry>>>> = OnceLock::new();
static PHONE_DATA_UPDATE: OnceLock<Arc<Mutex<std::time::Instant>>> = OnceLock::new();
// Track which device's phone data we have cached
static PHONE_DATA_DEVICE_ID: OnceLock<Arc<Mutex<Option<String>>>> = OnceLock::new();

// Track if initial sync has been done for each category
static PHONE_SYNC_DONE: OnceLock<Arc<Mutex<PhoneSyncState>>> = OnceLock::new();

#[derive(Debug, Clone, Default)]
pub struct PhoneSyncState {
    pub messages_synced: bool,
    pub calls_synced: bool,
    pub contacts_synced: bool,
}

pub fn get_discovery_active() -> &'static Arc<Mutex<bool>> {
    DISCOVERY_ACTIVE.get_or_init(|| Arc::new(Mutex::new(false)))
}

pub fn set_discovery_active(value: bool) {
    *get_discovery_active().lock_or_recover() = value;
}

pub fn is_discovery_active() -> bool {
    *get_discovery_active().lock_or_recover()
}

pub fn get_media_enabled() -> &'static Arc<Mutex<bool>> {
    MEDIA_ENABLED.get_or_init(|| {
        // Initialize from persistent settings
        let settings = load_settings();
        Arc::new(Mutex::new(settings.media_enabled))
    })
}

static REMOTE_COMMANDS_ENABLED: OnceLock<Arc<Mutex<bool>>> = OnceLock::new();

pub fn get_remote_commands_enabled() -> &'static Arc<Mutex<bool>> {
    REMOTE_COMMANDS_ENABLED.get_or_init(|| {
        // Initialize from persistent settings
        let settings = load_settings();
        Arc::new(Mutex::new(settings.remote_commands_enabled))
    })
}

pub fn get_pairing_mode_state() -> &'static Arc<Mutex<bool>> {
    PAIRING_MODE.get_or_init(|| Arc::new(Mutex::new(true)))
}

pub fn set_pairing_mode_state(enabled: bool) {
    *get_pairing_mode_state().lock_or_recover() = enabled;
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMedia {
    pub state: MediaState,
    pub source_device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedDeviceInfo {
    pub name: String,
    pub ip: String,
    pub port: u16,
    pub device_type: DeviceType,
    #[serde(default)]
    pub role: DeviceRole,
    #[serde(default)]
    pub capabilities: DeviceCapabilities,
}

pub fn get_devices_store() -> &'static Arc<Mutex<HashMap<String, DeviceInfo>>> {
    DEVICES.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

/// Return the currently *active* (online, trusted, non-pending) devices.
/// Offline devices are represented in the store with `ip == "0.0.0.0"`, so an
/// empty/placeholder IP means the device is not currently reachable.
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub fn get_active_devices() -> Vec<DeviceInfo> {
    get_devices_store()
        .lock_or_recover()
        .values()
        .filter(|d| d.is_trusted && !d.is_pending && !d.ip.is_empty() && d.ip != "0.0.0.0")
        .cloned()
        .collect()
}

/// Resolve a device id by display name, preferring a reachable entry.
///
/// Names are not unique in the store: trusted-but-offline devices linger with
/// `ip == "0.0.0.0"` and a stale port, so an unfiltered name match can bind to
/// a dead entry and silently drop media commands as "offline".
pub fn find_device_id_by_name(name: &str) -> Option<String> {
    pick_device_id_by_name(&get_devices_store().lock_or_recover(), name)
}

fn pick_device_id_by_name(store: &HashMap<String, DeviceInfo>, name: &str) -> Option<String> {
    store
        .values()
        .find(|d| d.name == name && d.ip != "0.0.0.0")
        .or_else(|| store.values().find(|d| d.name == name))
        .map(|d| d.id.clone())
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub fn get_selected_device() -> Option<DeviceInfo> {
    let id = SELECTED_DEVICE
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .lock_or_recover()
        .clone()?;
    get_devices_store().lock_or_recover().get(&id).cloned()
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub fn get_default_device() -> Option<DeviceInfo> {
    if let Some(selected) = get_selected_device() {
        return Some(selected);
    }

    // Prefer a device that is currently reachable (online, trusted, non-pending).
    // Trusted-but-offline devices also live in the store with `ip == "0.0.0.0"`
    // and a stale port, so an unfiltered scan could otherwise resolve to an
    // unreachable device and leave sends hanging silently.
    if let Some(device) = get_active_devices().into_iter().next() {
        return Some(device);
    }

    // Fallback to the first trusted device in active stores
    if let Some(device) = get_devices_store()
        .lock_or_recover()
        .values()
        .find(|d| d.is_trusted)
        .cloned()
    {
        return Some(device);
    }

    None
}

pub fn set_selected_device(device_id: Option<String>) {
    let mut guard = SELECTED_DEVICE
        .get_or_init(|| Arc::new(Mutex::new(None)))
        .lock_or_recover();
    *guard = device_id;
}

pub fn get_transfer_status() -> &'static Arc<Mutex<TransferStatus>> {
    TRANSFER_STATUS.get_or_init(|| Arc::new(Mutex::new(TransferStatus::Idle)))
}

pub fn get_active_outgoing_transfer_id() -> &'static Arc<Mutex<Option<String>>> {
    ACTIVE_OUTGOING_TRANSFER_ID.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn set_active_outgoing_transfer_id(id: Option<String>) {
    *get_active_outgoing_transfer_id().lock_or_recover() = id;
}

pub fn get_active_incoming_transfer_id() -> &'static Arc<Mutex<Option<String>>> {
    ACTIVE_INCOMING_TRANSFER_ID.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn set_active_incoming_transfer_id(id: Option<String>) {
    *get_active_incoming_transfer_id().lock_or_recover() = id;
}

// ---------------------------------------------------------------------------
// Live-transfer registries.
//
// The single "active" slots above are overwritten by every new transfer, so
// with concurrent transfers the Cancel action could only ever reach the most
// recent one. These sets track EVERY live transfer id (inserted on
// TransferStarting, removed on Completed/Failed/Cancelled) and are the source
// of truth for cancellation.
// ---------------------------------------------------------------------------

static LIVE_OUTGOING_TRANSFER_IDS: OnceLock<Arc<Mutex<std::collections::HashSet<String>>>> =
    OnceLock::new();
static LIVE_INCOMING_TRANSFER_IDS: OnceLock<Arc<Mutex<std::collections::HashSet<String>>>> =
    OnceLock::new();

pub fn get_live_outgoing_transfer_ids() -> &'static Arc<Mutex<std::collections::HashSet<String>>> {
    LIVE_OUTGOING_TRANSFER_IDS
        .get_or_init(|| Arc::new(Mutex::new(std::collections::HashSet::new())))
}

pub fn get_live_incoming_transfer_ids() -> &'static Arc<Mutex<std::collections::HashSet<String>>> {
    LIVE_INCOMING_TRANSFER_IDS
        .get_or_init(|| Arc::new(Mutex::new(std::collections::HashSet::new())))
}

/// Set transfer status with auto-reset after completion or failure.
/// After Completed, Failed, or Cancelled status, automatically resets to Idle after a delay.
pub fn set_transfer_status(status: TransferStatus) {
    let should_auto_reset = matches!(
        status,
        TransferStatus::Completed { .. }
            | TransferStatus::Failed { .. }
            | TransferStatus::Cancelled { .. }
    );

    *get_transfer_status().lock_or_recover() = status;

    if should_auto_reset {
        // Use tokio timer instead of std::thread for better resource management
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            let mut guard = get_transfer_status().lock_or_recover();
            // Only reset if still in Completed, Failed, or Cancelled state (not if a new transfer started)
            if matches!(
                *guard,
                TransferStatus::Completed { .. }
                    | TransferStatus::Failed { .. }
                    | TransferStatus::Cancelled { .. }
            ) {
                *guard = TransferStatus::Idle;
            }
        });
    }
}

pub fn get_notifications() -> &'static Arc<Mutex<Vec<Notification>>> {
    NOTIFICATIONS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

pub fn get_notification_counter() -> &'static Arc<Mutex<u64>> {
    NOTIFICATION_COUNTER.get_or_init(|| Arc::new(Mutex::new(0)))
}

pub fn get_last_clipboard() -> &'static Arc<Mutex<String>> {
    LAST_CLIPBOARD.get_or_init(|| Arc::new(Mutex::new(String::new())))
}

pub fn get_last_remote_update() -> &'static Arc<Mutex<std::time::Instant>> {
    LAST_REMOTE_UPDATE.get_or_init(|| Arc::new(Mutex::new(std::time::Instant::now())))
}

pub fn get_last_remote_clipboard_content() -> &'static Arc<Mutex<String>> {
    LAST_REMOTE_CLIPBOARD_CONTENT.get_or_init(|| Arc::new(Mutex::new(String::new())))
}

pub fn set_last_remote_clipboard_content(content: String) {
    *get_last_remote_clipboard_content().lock_or_recover() = content;
}

pub fn get_pairing_requests() -> &'static Arc<Mutex<Vec<PairingRequest>>> {
    PAIRING_REQUESTS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

pub fn get_pending_pairings() -> &'static Arc<Mutex<HashSet<String>>> {
    PENDING_PAIRINGS.get_or_init(|| Arc::new(Mutex::new(HashSet::new())))
}

pub fn get_file_transfer_requests() -> &'static Arc<Mutex<HashMap<String, FileTransferRequest>>> {
    FILE_TRANSFER_REQUESTS.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

pub fn get_current_media() -> &'static Arc<Mutex<Option<RemoteMedia>>> {
    CURRENT_MEDIA.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn get_last_remote_media_device_id() -> &'static Arc<Mutex<Option<String>>> {
    LAST_REMOTE_MEDIA_DEVICE_ID.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn add_file_transfer_request(request: FileTransferRequest) {
    let mut requests = get_file_transfer_requests().lock_or_recover();
    requests.insert(request.id.clone(), request);
    drop(requests);
    notify_ui_state_changed();
}

pub fn remove_file_transfer_request(id: &str) -> Option<FileTransferRequest> {
    let mut requests = get_file_transfer_requests().lock_or_recover();
    let removed = requests.remove(id);
    drop(requests);
    notify_ui_state_changed();
    removed
}

/// Cleanup old transfer requests that have been pending for too long (5 minutes).
/// This prevents unbounded growth of the transfer requests map.
pub fn cleanup_old_transfer_requests() {
    let mut requests = get_file_transfer_requests().lock_or_recover();
    let now = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(300); // 5 minutes
    requests.retain(|_, req| now.duration_since(req.timestamp) < timeout);
}

/// Whether macOS system notifications can be delivered.
///
/// macOS goes through `UNUserNotificationCenter`, which needs a bundled, signed
/// app (a plain `cargo run` binary has no bundle). The answer is cached for the
/// process, so enabling the permission in System Settings requires a relaunch.
#[cfg(target_os = "macos")]
pub(crate) fn macos_system_notifications_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(|| match notify_rust::request_auth_blocking() {
        Ok(true) => true,
        Ok(false) => {
            tracing::debug!("macOS notification permission was denied");
            false
        }
        Err(error) => {
            tracing::warn!("macOS system notifications unavailable: {}", error);
            false
        }
    })
}

/// Open macOS System Settings on Connected's Notifications page.
#[cfg(target_os = "macos")]
pub(crate) fn open_macos_notification_settings() {
    const PANE: &str = "x-apple.systempreferences:com.apple.preference.notifications";
    const BUNDLE_ID: &str = "com.connected.app";
    let url = format!("{PANE}?id={BUNDLE_ID}");
    if let Err(error) = std::process::Command::new("open").arg(url).spawn() {
        tracing::warn!("Failed to open macOS notification settings: {}", error);
    }
}

/// AppUserModelID used for Windows toast notifications.
///
/// Packaged (Store/MSIX) builds must use the AUMID derived from the package
/// identity. Passing another app's AUMID makes Windows accept the toast and
/// then silently drop it in the shell. Unpackaged builds (such as `cargo run`)
/// fall back to PowerShell's registered AUMID, as before.
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn notification_app_id() -> &'static str {
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows::Win32::Storage::Packaging::Appx::GetCurrentApplicationUserModelId;
    use windows::core::PWSTR;

    static APP_ID: OnceLock<String> = OnceLock::new();
    APP_ID.get_or_init(|| {
        let mut length = 0u32;
        let status = unsafe { GetCurrentApplicationUserModelId(&mut length, None) };
        if status == ERROR_INSUFFICIENT_BUFFER && length > 0 {
            let mut buffer = vec![0u16; length as usize];
            let status = unsafe {
                GetCurrentApplicationUserModelId(&mut length, Some(PWSTR(buffer.as_mut_ptr())))
            };
            if status == ERROR_SUCCESS {
                let length = (length as usize).min(buffer.len());
                let end = buffer[..length]
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(length);
                if end > 0 {
                    return String::from_utf16_lossy(&buffer[..end]);
                }
            }
        }
        tauri_winrt_notification::Toast::POWERSHELL_APP_ID.to_string()
    })
}

/// Builds a system notification configured with the platform's app identity.
pub(crate) fn system_notification() -> notify_rust::Notification {
    #[allow(unused_mut)]
    let mut notification = notify_rust::Notification::new();
    #[cfg(target_os = "windows")]
    notification.app_id(notification_app_id());
    notification
}

#[cfg(target_os = "linux")]
static PORTAL_NOTIFICATION_ID: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "linux")]
type FlatpakNotificationAction = Box<dyn FnOnce() + Send>;

#[cfg(target_os = "linux")]
pub(crate) fn send_flatpak_notification(
    title: &str,
    body: &str,
    action: Option<(&str, FlatpakNotificationAction)>,
) -> Result<(), String> {
    use ashpd::desktop::notification::{Button, Notification, NotificationProxy, Priority};
    use futures_util::StreamExt;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    let title = title.to_string();
    let body = body.to_string();
    let action = action.map(|(label, callback)| (label.to_string(), callback));

    runtime.block_on(async move {
        let proxy = NotificationProxy::new()
            .await
            .map_err(|error| error.to_string())?;
        let id = format!(
            "connected-{}",
            PORTAL_NOTIFICATION_ID.fetch_add(1, Ordering::Relaxed)
        );
        let mut notification = Notification::new(&title)
            .body(body.as_str())
            .priority(Priority::High);
        let mut actions = if let Some((label, _)) = &action {
            notification = notification
                .default_action("default")
                .button(Button::new(label, "default"));
            Some(Box::pin(
                proxy
                    .receive_action_invoked()
                    .await
                    .map_err(|error| error.to_string())?,
            ))
        } else {
            None
        };
        proxy
            .add_notification(&id, notification)
            .await
            .map_err(|error| error.to_string())?;
        if let (Some(stream), Some((_, callback))) = (actions.as_mut(), action) {
            while let Some(invoked) = stream.next().await {
                if invoked.id() == id && invoked.name() == "default" {
                    callback();
                    break;
                }
            }
        }
        Ok(())
    })
}

/// Add a notification to the in-app toast stack.
///
/// This is the fallback whenever a system notification cannot be delivered:
/// the backend failed, or the target has no desktop notification backend at
/// all. Normally nothing is pushed when the system backend works.
pub(crate) fn add_in_app_notification(title: &str, message: &str, icon: &'static str) {
    let mut counter = get_notification_counter().lock_or_recover();
    *counter += 1;
    let id = *counter;
    drop(counter);

    let notification = Notification {
        id,
        title: title.to_string(),
        message: message.to_string(),
        icon,
        timestamp: std::time::Instant::now(),
    };

    let mut notifications = get_notifications().lock_or_recover();
    notifications.push(notification);
    // Keep only last 5 notifications
    if notifications.len() > 5 {
        notifications.remove(0);
    }
    drop(notifications);
    notify_ui_state_changed();
}

pub fn add_notification(title: &str, message: &str, icon: &'static str) {
    if !get_notifications_enabled_setting() {
        return;
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let summary = title.to_string();
        let body = format!("{} {}", icon, message);
        let (fallback_title, fallback_message) = (title.to_string(), message.to_string());
        std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            {
                if !macos_system_notifications_ready() {
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                    return;
                }
            }
            #[cfg(target_os = "linux")]
            if connected_core::update::is_installed_via_flatpak() {
                if let Err(e) = send_flatpak_notification(&summary, &body, None) {
                    tracing::warn!("Failed to show portal notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
                return;
            }
            if let Err(e) = system_notification()
                .summary(&summary)
                .body(&body)
                .urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never)
                .show()
            {
                tracing::warn!("Failed to show system notification: {}", e);
                add_in_app_notification(&fallback_title, &fallback_message, icon);
            }
        });
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    add_in_app_notification(title, message, icon);
}

#[cfg(target_os = "linux")]
fn open_file_with_system(path: &std::path::Path) {
    if let Err(e) = std::process::Command::new("xdg-open").arg(path).spawn() {
        tracing::warn!("Failed to open received file {}: {}", path.display(), e);
    }
}

#[cfg(target_os = "macos")]
fn open_file_with_system(path: &std::path::Path) {
    if let Err(e) = std::process::Command::new("open").arg(path).spawn() {
        tracing::warn!("Failed to open received file {}: {}", path.display(), e);
    }
}

#[cfg(target_os = "windows")]
fn open_file_with_system(path: &std::path::Path) {
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    // Security: previously this went through `cmd /C start "" "<path>"`, which
    // allowed quote-escaping out of the quoting for peer-influenced filenames
    // (command injection). `explorer.exe <path>` passes the path as a single
    // argv entry — no shell interpretation — and opens files with their
    // default handler / folders in an Explorer window.
    if let Err(e) = std::process::Command::new("explorer.exe")
        .creation_flags(CREATE_NO_WINDOW)
        .arg(path)
        .spawn()
    {
        tracing::warn!("Failed to open received file {}: {}", path.display(), e);
    }
}

pub fn add_open_file_notification(
    title: &str,
    message: &str,
    icon: &'static str,
    file_path: &std::path::Path,
) {
    if !get_notifications_enabled_setting() {
        return;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let summary = title.to_string();
        let body = format!("{} {}", icon, message);
        let path = file_path.to_path_buf();
        let (fallback_title, fallback_message) = (title.to_string(), message.to_string());
        std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            {
                if !macos_system_notifications_ready() {
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                    return;
                }
            }
            #[cfg(target_os = "linux")]
            if connected_core::update::is_installed_via_flatpak() {
                let action_path = path.clone();
                if let Err(e) = send_flatpak_notification(
                    &summary,
                    &body,
                    Some((
                        "Open file",
                        Box::new(move || open_file_with_system(&action_path)),
                    )),
                ) {
                    tracing::warn!("Failed to show portal notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
                return;
            }
            match system_notification()
                .summary(&summary)
                .body(&body)
                .urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never)
                .action("default", "Open file")
                .show()
            {
                Ok(handle) => {
                    handle.wait_for_action(|action| {
                        if action == "default" {
                            open_file_with_system(&path);
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("Failed to show system notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
            }
        });
    }

    #[cfg(target_os = "windows")]
    {
        if get_notifications_enabled_setting() {
            let summary = title.to_string();
            let body = format!("{} {}", icon, message);
            let path = file_path.to_path_buf();
            let (fallback_title, fallback_message) = (title.to_string(), message.to_string());
            std::thread::spawn(move || {
                use tauri_winrt_notification::Toast;

                let toast = Toast::new(notification_app_id())
                    .title(&summary)
                    .text1(&body)
                    .add_button("Open", "open")
                    .on_activated(move |action| {
                        let should_open =
                            matches!(action.as_deref(), Some("open") | Some("") | None);

                        if should_open {
                            open_file_with_system(&path);
                        }
                        Ok(())
                    });

                if let Err(e) = toast.show() {
                    tracing::warn!("Failed to show system notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }

                // Keep callback alive for user interaction with this toast.
                std::thread::sleep(std::time::Duration::from_secs(30));
            });
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    add_in_app_notification(title, message, icon);
}

pub fn add_actionable_notification(title: &str, message: &str, icon: &'static str) {
    if !get_notifications_enabled_setting() {
        return;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let summary = title.to_string();
        let body = format!("{} {}", icon, message);
        let (fallback_title, fallback_message) = (title.to_string(), message.to_string());
        std::thread::spawn(move || {
            #[cfg(target_os = "macos")]
            {
                if !macos_system_notifications_ready() {
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                    return;
                }
            }
            #[cfg(target_os = "linux")]
            if connected_core::update::is_installed_via_flatpak() {
                if let Err(e) = send_flatpak_notification(
                    &summary,
                    &body,
                    Some(("Open Connected", Box::new(crate::ipc::send_wakeup_signal))),
                ) {
                    tracing::warn!("Failed to show portal notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
                return;
            }
            match system_notification()
                .summary(&summary)
                .body(&body)
                .urgency(notify_rust::Urgency::Critical)
                .timeout(notify_rust::Timeout::Never)
                .action("default", "Open Connected")
                .show()
            {
                Ok(handle) => {
                    handle.wait_for_action(|action| {
                        if action == "default" {
                            crate::ipc::send_wakeup_signal();
                        }
                    });
                }
                Err(e) => {
                    tracing::warn!("Failed to show system notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
            }
        });
    }

    #[cfg(target_os = "windows")]
    {
        if get_notifications_enabled_setting() {
            let summary = title.to_string();
            let body = format!("{} {}", icon, message);
            let (fallback_title, fallback_message) = (title.to_string(), message.to_string());
            std::thread::spawn(move || {
                if let Err(e) = system_notification()
                    .summary(&summary)
                    .body(&body)
                    .urgency(notify_rust::Urgency::Critical)
                    .timeout(notify_rust::Timeout::Never)
                    .show()
                {
                    tracing::warn!("Failed to show system notification: {}", e);
                    add_in_app_notification(&fallback_title, &fallback_message, icon);
                }
            });
        }

        // notify-rust does not provide click callbacks on Windows.
        // For actionable requests, immediately show the app so approval is one step.
        crate::ipc::send_wakeup_signal();
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    add_in_app_notification(title, message, icon);
}

pub fn get_current_remote_files() -> &'static Arc<Mutex<Option<Vec<FsEntry>>>> {
    REMOTE_FILES.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn get_current_remote_path() -> &'static Arc<Mutex<String>> {
    REMOTE_PATH.get_or_init(|| Arc::new(Mutex::new(String::from("/"))))
}

pub fn get_remote_files_update() -> &'static Arc<Mutex<std::time::Instant>> {
    REMOTE_FILES_UPDATE.get_or_init(|| Arc::new(Mutex::new(std::time::Instant::now())))
}

/// State for the recursive remote file search in the file browser.
/// `request_id` lets stale searches abort themselves when a newer
/// request has been issued.
#[derive(Debug, Clone, Default)]
pub struct RemoteSearchState {
    pub request_id: u64,
    pub results: Option<Vec<FsEntry>>,
}

pub fn get_remote_search() -> &'static Arc<Mutex<RemoteSearchState>> {
    REMOTE_SEARCH.get_or_init(|| Arc::new(Mutex::new(RemoteSearchState::default())))
}

pub fn get_remote_search_update() -> &'static Arc<Mutex<std::time::Instant>> {
    REMOTE_SEARCH_UPDATE.get_or_init(|| Arc::new(Mutex::new(std::time::Instant::now())))
}

pub fn get_thumbnails() -> &'static ThumbnailsMap {
    THUMBNAILS.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

const MAX_THUMBNAIL_CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_THUMBNAIL_CACHE_ENTRIES: usize = 512;

/// Insert a thumbnail while keeping the cache bounded. Browsing a large photo
/// folder should not pin an unbounded number of compressed thumbnails in RAM.
pub fn insert_thumbnail(path: String, data: Vec<u8>) {
    if data.is_empty() || data.len() > MAX_THUMBNAIL_CACHE_BYTES / 2 {
        return;
    }
    let mut thumbnails = get_thumbnails().lock_or_recover();
    if let Some(previous) = thumbnails.remove(&path) {
        let _ = previous;
    }
    let mut total_bytes: usize = thumbnails.values().map(Vec::len).sum();
    while !thumbnails.is_empty()
        && (total_bytes + data.len() > MAX_THUMBNAIL_CACHE_BYTES
            || thumbnails.len() >= MAX_THUMBNAIL_CACHE_ENTRIES)
    {
        let Some(oldest_key) = thumbnails.keys().next().cloned() else {
            break;
        };
        if let Some(removed) = thumbnails.remove(&oldest_key) {
            total_bytes = total_bytes.saturating_sub(removed.len());
        }
    }
    thumbnails.insert(path, data);
}

pub fn get_thumbnails_update() -> &'static Arc<Mutex<std::time::Instant>> {
    THUMBNAILS_UPDATE.get_or_init(|| Arc::new(Mutex::new(std::time::Instant::now())))
}

pub fn get_update_info() -> &'static Arc<Mutex<Option<UpdateInfo>>> {
    UPDATE_INFO.get_or_init(|| Arc::new(Mutex::new(None)))
}

// Telephony getters
pub fn get_phone_contacts() -> &'static Arc<Mutex<Vec<Contact>>> {
    PHONE_CONTACTS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

pub fn get_phone_conversations() -> &'static Arc<Mutex<Vec<Conversation>>> {
    PHONE_CONVERSATIONS.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

pub fn get_phone_messages() -> &'static MessagesMap {
    PHONE_MESSAGES.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

pub fn get_phone_call_log() -> &'static Arc<Mutex<Vec<CallLogEntry>>> {
    PHONE_CALL_LOG.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

pub fn get_phone_data_update() -> &'static Arc<Mutex<std::time::Instant>> {
    PHONE_DATA_UPDATE.get_or_init(|| Arc::new(Mutex::new(std::time::Instant::now())))
}

pub fn set_phone_contacts(contacts: Vec<Contact>) {
    *get_phone_contacts().lock_or_recover() = contacts;
    *get_phone_data_update().lock_or_recover() = std::time::Instant::now();
}

pub fn set_phone_conversations(conversations: Vec<Conversation>) {
    *get_phone_conversations().lock_or_recover() = conversations;
    *get_phone_data_update().lock_or_recover() = std::time::Instant::now();
}

pub fn set_phone_messages(thread_id: String, messages: Vec<SmsMessage>) {
    get_phone_messages()
        .lock_or_recover()
        .insert(thread_id, messages);
    *get_phone_data_update().lock_or_recover() = std::time::Instant::now();
}

pub fn set_phone_call_log(entries: Vec<CallLogEntry>) {
    *get_phone_call_log().lock_or_recover() = entries;
    *get_phone_data_update().lock_or_recover() = std::time::Instant::now();
}

// Phone data device tracking
pub fn get_phone_data_device_id() -> &'static Arc<Mutex<Option<String>>> {
    PHONE_DATA_DEVICE_ID.get_or_init(|| Arc::new(Mutex::new(None)))
}

pub fn get_phone_sync_state() -> &'static Arc<Mutex<PhoneSyncState>> {
    PHONE_SYNC_DONE.get_or_init(|| Arc::new(Mutex::new(PhoneSyncState::default())))
}

pub fn set_phone_data_device(device_id: Option<String>) -> bool {
    let should_clear = {
        let mut id_guard = get_phone_data_device_id().lock_or_recover();
        if *id_guard != device_id {
            *id_guard = device_id;
            true
        } else {
            false
        }
    };

    if should_clear {
        // Device changed, clear cached data and sync state
        // We do this outside the id_guard lock to prevent deadlocks
        *get_phone_sync_state().lock_or_recover() = PhoneSyncState::default();
        *get_phone_contacts().lock_or_recover() = Vec::new();
        *get_phone_conversations().lock_or_recover() = Vec::new();
        *get_phone_messages().lock_or_recover() = HashMap::new();
        *get_phone_call_log().lock_or_recover() = Vec::new();
    }
    should_clear
}

pub fn clear_phone_sync_flags(messages: bool, calls: bool, contacts: bool) {
    let mut sync = get_phone_sync_state().lock_or_recover();
    if messages {
        sync.messages_synced = false;
    }
    if calls {
        sync.calls_synced = false;
    }
    if contacts {
        sync.contacts_synced = false;
    }
}

pub fn mark_messages_synced() {
    get_phone_sync_state().lock_or_recover().messages_synced = true;
}

pub fn mark_calls_synced() {
    get_phone_sync_state().lock_or_recover().calls_synced = true;
}

pub fn mark_contacts_synced() {
    get_phone_sync_state().lock_or_recover().contacts_synced = true;
}

pub fn is_messages_synced() -> bool {
    get_phone_sync_state().lock_or_recover().messages_synced
}

pub fn is_calls_synced() -> bool {
    get_phone_sync_state().lock_or_recover().calls_synced
}

pub fn is_contacts_synced() -> bool {
    get_phone_sync_state().lock_or_recover().contacts_synced
}

// Settings accessors that use persistent storage
pub fn get_clipboard_sync_enabled() -> bool {
    get_app_settings().lock_or_recover().clipboard_sync_enabled
}

pub fn set_clipboard_sync_enabled(enabled: bool) {
    update_setting(|s| s.clipboard_sync_enabled = enabled);
}

pub fn get_media_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().media_enabled
}

pub fn set_media_enabled_setting(enabled: bool) {
    update_setting(|s| s.media_enabled = enabled);
}

pub fn get_pairing_mode_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().pairing_mode_enabled
}

pub fn set_pairing_mode_enabled_setting(enabled: bool) {
    update_setting(|s| s.pairing_mode_enabled = enabled);
}

#[cfg(target_os = "windows")]
pub fn get_firewall_prompt_dismissed_setting() -> bool {
    get_app_settings()
        .lock_or_recover()
        .firewall_prompt_dismissed
}

#[cfg(target_os = "windows")]
pub fn set_firewall_prompt_dismissed_setting(dismissed: bool) {
    update_setting(|s| s.firewall_prompt_dismissed = dismissed);
}

pub fn get_remote_commands_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().remote_commands_enabled
}

pub fn set_remote_commands_enabled_setting(enabled: bool) {
    update_setting(|s| s.remote_commands_enabled = enabled);
}

pub fn get_remote_input_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().remote_input_enabled
}

pub fn set_remote_input_enabled_setting(enabled: bool) {
    update_setting(|s| s.remote_input_enabled = enabled);
}

/// xdg-desktop-portal restore tokens only exist on the Linux Wayland backend.
#[cfg(target_os = "linux")]
pub fn get_remote_input_restore_token() -> Option<String> {
    get_app_settings()
        .lock_or_recover()
        .remote_input_restore_token
        .clone()
}

#[cfg(target_os = "linux")]
pub fn set_remote_input_restore_token(token: Option<String>) {
    update_setting(|s| s.remote_input_restore_token = token);
}

pub fn get_auto_sync_messages() -> bool {
    get_app_settings().lock_or_recover().auto_sync_messages
}

pub fn set_auto_sync_messages(enabled: bool) {
    update_setting(|s| s.auto_sync_messages = enabled);
}

pub fn get_auto_sync_calls() -> bool {
    get_app_settings().lock_or_recover().auto_sync_calls
}

pub fn set_auto_sync_calls(enabled: bool) {
    update_setting(|s| s.auto_sync_calls = enabled);
}

pub fn get_auto_sync_contacts() -> bool {
    get_app_settings().lock_or_recover().auto_sync_contacts
}

pub fn set_auto_sync_contacts(enabled: bool) {
    update_setting(|s| s.auto_sync_contacts = enabled);
}

pub fn get_notifications_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().notifications_enabled
}

pub fn set_notifications_enabled_setting(enabled: bool) {
    update_setting(|s| s.notifications_enabled = enabled);
}

pub fn get_show_tray_icon_setting() -> bool {
    get_app_settings().lock_or_recover().show_tray_icon
}

pub fn set_show_tray_icon_setting(enabled: bool) {
    update_setting(|s| s.show_tray_icon = enabled);
}

pub fn get_autostart_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().autostart_enabled
}

pub fn set_autostart_enabled_setting(enabled: bool) {
    update_setting(|s| s.autostart_enabled = enabled);
}

pub fn get_theme_mode_setting() -> ThemeModeSetting {
    get_app_settings().lock_or_recover().theme_mode.clone()
}

pub fn set_theme_mode_setting(mode: ThemeModeSetting) {
    update_setting(|s| s.theme_mode = mode);
}

pub fn get_blur_enabled_setting() -> bool {
    get_app_settings().lock_or_recover().blur_enabled
}

pub fn set_blur_enabled_setting(enabled: bool) {
    update_setting(|s| s.blur_enabled = enabled);
}

pub fn get_blur_strength_setting() -> u8 {
    get_app_settings().lock_or_recover().blur_strength
}

pub fn set_blur_strength_setting(strength: u8) {
    update_setting(|s| s.blur_strength = strength.min(100));
}

pub fn get_device_name_setting() -> Option<String> {
    get_app_settings().lock_or_recover().device_name.clone()
}

pub fn set_device_name_setting(name: String) {
    update_setting(|s| s.device_name = Some(name));
}

pub fn get_download_directory_setting() -> Option<String> {
    get_app_settings()
        .lock_or_recover()
        .download_directory
        .clone()
}

pub fn set_download_directory_setting(path: Option<String>) {
    update_setting(|s| s.download_directory = path);
}

pub fn get_shared_folder_setting() -> Option<String> {
    get_app_settings().lock_or_recover().shared_folder.clone()
}

pub fn set_shared_folder_setting(path: Option<String>) {
    update_setting(|s| s.shared_folder = path);
}

pub fn get_transfer_file_paths() -> &'static Arc<Mutex<HashMap<String, PathBuf>>> {
    TRANSFER_FILE_PATHS.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

pub fn store_transfer_path(transfer_id: String, path: PathBuf) {
    // lock_or_recover: a poisoned map here would silently disable auto-retry
    // and cancel-mapping for every future transfer (the rest of the module
    // recovers from poisoning — these two accessors were the outliers).
    get_transfer_file_paths()
        .lock_or_recover()
        .insert(transfer_id, path);
}

pub fn remove_transfer_path(transfer_id: &str) -> Option<PathBuf> {
    get_transfer_file_paths()
        .lock_or_recover()
        .remove(transfer_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lock_or_recover_basic() {
        let m = Mutex::new(10);
        {
            let mut guard = m.lock_or_recover();
            *guard += 5;
        }
        assert_eq!(*m.lock().unwrap(), 15);
    }

    #[test]
    fn test_settings_toggles() {
        // Assume default state
        let init_clip = get_clipboard_sync_enabled();
        set_clipboard_sync_enabled(!init_clip);
        assert_eq!(get_clipboard_sync_enabled(), !init_clip);

        let init_media = get_media_enabled_setting();
        set_media_enabled_setting(!init_media);
        assert_eq!(get_media_enabled_setting(), !init_media);

        let init_notif = get_notifications_enabled_setting();
        set_notifications_enabled_setting(!init_notif);
        assert_eq!(get_notifications_enabled_setting(), !init_notif);

        let init_tray = get_show_tray_icon_setting();
        set_show_tray_icon_setting(!init_tray);
        assert_eq!(get_show_tray_icon_setting(), !init_tray);
    }

    #[cfg(windows)]
    #[test]
    fn replace_file_reports_retryable_win32_error_when_destination_is_locked() {
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = std::env::temp_dir().join(format!(
            "connected-replace-file-test-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        let tmp = dir.join("settings.json.tmp");
        let target = dir.join("settings.json");
        fs::write(&tmp, "new").unwrap();
        fs::write(&target, "old").unwrap();

        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&target)
            .unwrap();
        let err = replace_file(&tmp, &target).expect_err("locked destination should fail");
        assert!(
            is_transient_io_error(&err),
            "expected retryable Win32 error, got {:?}",
            err
        );
        drop(lock);

        replace_file(&tmp, &target).expect("unlocked destination should be replaced");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_settings_without_blur_fields_use_defaults() {
        // Settings files written before the blur controls existed must keep
        // loading: blur defaults to enabled at the previous visual strength.
        let settings: AppSettings = serde_json::from_str(r#"{"clipboard_sync_enabled":false}"#)
            .expect("legacy settings should still parse");
        assert!(settings.blur_enabled);
        assert_eq!(settings.blur_strength, 40);
    }

    #[test]
    fn test_get_default_device_prefers_online_over_offline() {
        // Trusted-but-offline devices are kept in the store with `ip == "0.0.0.0"`
        // and a stale port. The default-device resolution must never pick one
        // while a reachable device exists.
        let offline = DeviceInfo {
            id: "offline-ghost".to_string(),
            name: "Offline Ghost".to_string(),
            ip: "0.0.0.0".to_string(),
            port: 47634,
            device_type: DeviceType::Android,
            role: DeviceRole::Mobile,
            capabilities: DeviceCapabilities::for_role(DeviceRole::Mobile),
            is_trusted: true,
            is_pending: false,
        };
        let online = DeviceInfo {
            id: "online-phone".to_string(),
            name: "Online Phone".to_string(),
            ip: "10.146.96.99".to_string(),
            port: 41165,
            device_type: DeviceType::Android,
            role: DeviceRole::Mobile,
            capabilities: DeviceCapabilities::for_role(DeviceRole::Mobile),
            is_trusted: true,
            is_pending: false,
        };

        set_selected_device(None);
        {
            let mut store = get_devices_store().lock_or_recover();
            store.insert(offline.id.clone(), offline);
            store.insert(online.id.clone(), online);
        }

        let resolved = get_default_device().expect("a device should be resolved");
        assert_eq!(resolved.id, "online-phone");
        assert_ne!(resolved.ip, "0.0.0.0");

        get_devices_store().lock_or_recover().clear();
    }

    #[test]
    fn test_find_device_id_by_name_prefers_online_over_offline() {
        // Offline ghosts can share a display name with the real device (several
        // saved entries for the same phone). Name-based resolution must bind to
        // the reachable entry while one exists.
        let offline = DeviceInfo {
            id: "ghost".to_string(),
            name: "Nothing A063".to_string(),
            ip: "0.0.0.0".to_string(),
            port: 47634,
            device_type: DeviceType::Android,
            role: DeviceRole::Mobile,
            capabilities: DeviceCapabilities::for_role(DeviceRole::Mobile),
            is_trusted: true,
            is_pending: false,
        };
        let online = DeviceInfo {
            id: "live".to_string(),
            name: "Nothing A063".to_string(),
            ip: "10.146.96.99".to_string(),
            port: 41165,
            device_type: DeviceType::Android,
            role: DeviceRole::Mobile,
            capabilities: DeviceCapabilities::for_role(DeviceRole::Mobile),
            is_trusted: true,
            is_pending: false,
        };

        let mut store = HashMap::new();
        store.insert(offline.id.clone(), offline);
        store.insert(online.id.clone(), online);

        assert_eq!(
            pick_device_id_by_name(&store, "Nothing A063").as_deref(),
            Some("live")
        );
        assert_eq!(pick_device_id_by_name(&store, "Unknown Device"), None);
    }
}
