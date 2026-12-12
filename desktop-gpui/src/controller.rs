use crate::fs_provider::DesktopFilesystemProvider;
#[cfg(target_os = "linux")]
use crate::mpris_server::bus_name;
use crate::mpris_server::{MprisUpdate, send_mpris_update};
use crate::state::{
    DeviceInfo, FileTransferRequest, LockOrRecover, PairingRequest, PreviewData, RemoteMedia,
    SavedDeviceInfo, TransferStatus, add_actionable_notification, add_file_transfer_request,
    add_notification, add_open_file_notification, find_device_id_by_name, flush_settings,
    get_auto_sync_messages, get_autostart_enabled_setting, get_clipboard_sync_enabled,
    get_current_media, get_current_remote_files, get_current_remote_path, get_device_name_setting,
    get_devices_store, get_download_directory_setting, get_last_clipboard,
    get_last_remote_clipboard_content, get_last_remote_media_device_id, get_last_remote_update,
    get_live_incoming_transfer_ids, get_live_outgoing_transfer_ids, get_media_enabled,
    get_pairing_mode_enabled_setting, get_pairing_mode_state, get_pairing_requests,
    get_pending_pairings, get_phone_conversations, get_phone_data_update, get_phone_messages,
    get_preview_data, get_remote_commands_enabled, get_remote_files_update,
    get_remote_input_enabled_setting, get_remote_search, get_remote_search_update,
    get_saved_devices_setting, get_transfer_status, is_auto_accept_enabled, mark_calls_synced,
    mark_contacts_synced, mark_messages_synced, notify_ui_state_changed,
    remove_device_from_settings, remove_file_transfer_request, remove_transfer_path,
    save_device_to_settings, set_active_incoming_transfer_id, set_active_outgoing_transfer_id,
    set_autostart_enabled_setting, set_device_name_setting, set_discovery_active,
    set_download_directory_setting, set_last_remote_clipboard_content,
    set_pairing_mode_enabled_setting, set_pairing_mode_state, set_phone_call_log,
    set_phone_contacts, set_phone_conversations, set_phone_messages, set_sdk_initialized,
    set_shared_folder_setting, set_transfer_status, store_transfer_path,
};
use crate::utils::{get_hostname, get_system_clipboard, set_system_clipboard};
use connected_core::filesystem::{FsEntry, FsEntryType};
use connected_core::telephony::TelephonyMessage;
#[cfg(not(target_os = "windows"))]
use connected_core::update::UpdateChecker;
#[cfg(target_os = "macos")]
use connected_core::update::install_macos_update;
#[cfg(target_os = "linux")]
use connected_core::update::{
    install_linux_appimage_update, install_linux_flatpak_update, is_installed_via_flatpak,
    is_running_as_appimage,
};
use connected_core::{
    ConnectedClient, ConnectedEvent, DeviceType, MediaCommand, MediaControlMessage, MediaState,
    RemoteCommand,
};
#[cfg(target_os = "linux")]
use mpris::PlaybackStatus;
#[cfg(target_os = "linux")]
use once_cell::sync::Lazy;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedReceiver;
use tracing::{debug, error, info, warn};

/// Cached MPRIS player names to avoid repeated DBus ListNames queries.
/// Cache is invalidated after MPRIS_CACHE_TTL.
#[cfg(target_os = "linux")]
static MPRIS_NAMES_CACHE: Lazy<Mutex<(Vec<String>, Instant)>> =
    Lazy::new(|| Mutex::new((Vec::new(), Instant::now() - Duration::from_secs(60))));

#[cfg(target_os = "linux")]
const MPRIS_CACHE_TTL: Duration = Duration::from_secs(5);

/// Choose a safe, non-overwriting destination for a remotely named file.
///
/// Remote directory listings are untrusted input. Sanitizing the leaf before
/// joining it prevents traversal, while reserving names in this batch prevents
/// two search results with the same basename from overwriting one another.
fn unique_download_path(
    download_dir: &Path,
    remote_name: &str,
    reserved: &mut HashSet<PathBuf>,
) -> PathBuf {
    let safe_name = connected_core::file_transfer::sanitize_filename(remote_name);
    let safe_path = Path::new(&safe_name);
    let stem = safe_path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("unnamed");
    let extension = safe_path
        .extension()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();

    for suffix in 0u64.. {
        let candidate_name = if suffix == 0 {
            safe_name.clone()
        } else {
            format!("{stem} ({suffix}){extension}")
        };
        let candidate = download_dir.join(candidate_name);
        if !candidate.exists() && reserved.insert(candidate.clone()) {
            return candidate;
        }
    }

    unreachable!("download filename suffix space exhausted")
}

/// Handle of the currently-running media-state poller, so toggling media
/// control off→on aborts the previous poller instead of stacking duplicates.
static MEDIA_POLLER_HANDLE: once_cell::sync::Lazy<
    std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
> = once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));

/// Get cached MPRIS player names, refreshing if cache is stale.
#[cfg(target_os = "linux")]
fn get_cached_mpris_names() -> Option<Vec<String>> {
    use dbus::Message;
    use dbus::ffidisp::{BusType, Connection};

    let mut cache = MPRIS_NAMES_CACHE.lock().ok()?;
    let (ref mut names, ref mut last_update) = *cache;

    if last_update.elapsed() < MPRIS_CACHE_TTL && !names.is_empty() {
        return Some(names.clone());
    }

    // Refresh cache
    let conn = Connection::get_private(BusType::Session).ok()?;
    let msg = Message::new_method_call(
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "ListNames",
    )
    .ok()?;

    let all_names: Vec<String> = conn.send_with_reply_and_block(msg, 5000).ok()?.get1()?;

    let self_bus_name = bus_name();
    let mpris_names: Vec<String> = all_names
        .into_iter()
        .filter(|n| {
            n.starts_with("org.mpris.MediaPlayer2.")
                && !n.contains("playerctld")
                && !n.contains("kdeconnect")
                && n != &self_bus_name
        })
        .collect();

    *names = mpris_names.clone();
    *last_update = Instant::now();

    Some(mpris_names)
}

#[derive(Clone, Debug)]
pub enum AppAction {
    Init,
    RenameDevice {
        new_name: String,
    },
    SendFile {
        ip: String,
        port: u16,
        paths: Vec<String>,
    },
    SendClipboard {
        ip: String,
        port: u16,
        text: String,
    },
    SetClipboardSync(bool),
    PairWithDevice {
        ip: String,
        port: u16,
    },
    CancelPairing {
        device_id: String,
    },
    TrustDevice {
        fingerprint: String,
        name: String,
        device_id: String,
    },
    RejectDevice {
        fingerprint: String,
    },
    UnpairDevice {
        device_id: String,
    },
    SetPairingMode(bool),
    AcceptFileTransfer {
        transfer_id: String,
    },
    RejectFileTransfer {
        transfer_id: String,
    },
    CancelFileTransfer,
    ListRemoteFiles {
        ip: String,
        port: u16,
        path: String,
    },
    SearchRemote {
        ip: String,
        port: u16,
        path: String,
        query: String,
        request_id: u64,
        include_hidden: bool,
    },
    DownloadFile {
        ip: String,
        port: u16,
        remote_path: String,
        filename: String,
    },
    DownloadEntries {
        ip: String,
        port: u16,
        entries: Vec<FsEntry>,
    },
    PreviewFile {
        ip: String,
        port: u16,
        remote_path: String,
        filename: String,
    },
    OpenRemoteFile {
        ip: String,
        port: u16,
        remote_path: String,
        filename: String,
    },
    GetThumbnail {
        ip: String,
        port: u16,
        path: String,
    },
    ClosePreview,
    ToggleMediaControl {
        enabled: bool,
        notify: bool,
    },
    SetRemoteInputEnabled(bool),
    SendMediaCommand {
        ip: String,
        port: u16,
        command: MediaCommand,
    },
    ControlRemoteMedia(MediaCommand),
    SendRemoteCommand {
        ip: String,
        port: u16,
        command: RemoteCommand,
    },
    // Telephony actions
    RequestContactsSync {
        ip: String,
        port: u16,
    },
    RequestConversationsSync {
        ip: String,
        port: u16,
    },
    RequestCallLog {
        ip: String,
        port: u16,
        limit: u32,
    },
    RequestMessages {
        ip: String,
        port: u16,
        thread_id: String,
        limit: u32,
    },
    SendSms {
        ip: String,
        port: u16,
        to: String,
        body: String,
    },
    InitiateCall {
        ip: String,
        port: u16,
        number: String,
    },
    RefreshDiscovery,
    RefreshDevices,
    SetDownloadDirectory {
        path: String,
    },
    SetSharedFolder {
        path: String,
    },
    SetAutostart(bool),
    CheckForUpdates,
    PerformUpdate,
    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    PickAndSendFiles,
    Shutdown,
}

type MediaPollStateUpdate = (Option<String>, Option<String>, Option<String>, bool);

fn spawn_clipboard_monitor(client: Arc<ConnectedClient>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;

            if !get_clipboard_sync_enabled() {
                continue;
            }

            // Debounce local->remote propagation right after receiving a remote clipboard update.
            let last_remote_update = *get_last_remote_update().lock_or_recover();
            if last_remote_update.elapsed() < Duration::from_millis(1000) {
                continue;
            }

            let current_clip = tokio::task::spawn_blocking(get_system_clipboard)
                .await
                .unwrap_or_default();
            if current_clip.is_empty() {
                continue;
            }

            let last_clip = get_last_clipboard().lock_or_recover().clone();
            let last_remote_content = get_last_remote_clipboard_content()
                .lock_or_recover()
                .clone();
            if current_clip == last_clip || current_clip == last_remote_content {
                continue;
            }

            debug!(
                "Local clipboard changed. New content length: {}",
                current_clip.len()
            );
            *get_last_clipboard().lock_or_recover() = current_clip.clone();

            match client.broadcast_clipboard(current_clip).await {
                Ok(count) => {
                    if count == 0 {
                        info!("Clipboard broadcast sent to 0 devices (no trusted peers found)");
                    } else {
                        info!("Clipboard broadcast sent to {} devices", count);
                    }
                }
                Err(e) => {
                    error!("Clipboard broadcast failed: {}", e);
                }
            }
        }
    })
}

fn spawn_event_loop(
    c: Arc<ConnectedClient>,
    mut events: tokio::sync::broadcast::Receiver<ConnectedEvent>,
) {
    fn is_cancelled_error(error: &str) -> bool {
        let lower = error.to_ascii_lowercase();
        lower.contains("cancelled") || lower.contains("canceled")
    }

    fn check_disk_space(size: u64) -> Result<(), String> {
        let download_dir = get_download_directory_setting()
            .map(std::path::PathBuf::from)
            .or_else(dirs::download_dir)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        // The directory may have been deleted/moved since it was configured;
        // recreate it so available_space() can stat it instead of failing every
        // incoming transfer below.
        if let Err(e) = std::fs::create_dir_all(&download_dir) {
            tracing::warn!(
                "Download dir {} unavailable ({}); skipping disk-space check",
                download_dir.display(),
                e
            );
            return Ok(());
        }
        match fs2::available_space(&download_dir) {
            Ok(available) if available < size => {
                let needed_mb = size as f64 / 1_048_576.0;
                let avail_mb = available as f64 / 1_048_576.0;
                Err(format!(
                    "Not enough disk space. Need {:.0} MB but only {:.0} MB available in {}",
                    needed_mb,
                    avail_mb,
                    download_dir.display()
                ))
            }
            Ok(_) => Ok(()),
            // Cannot stat ≠ insufficient space — allow with a warning rather
            // than silently rejecting every transfer.
            Err(e) => {
                tracing::warn!(
                    "Disk-space check failed for {} ({}); allowing transfer",
                    download_dir.display(),
                    e
                );
                Ok(())
            }
        }
    }

    let c_clone = c.clone();
    tokio::spawn(async move {
        #[cfg(target_os = "linux")]
        let last_player_identity = Arc::new(std::sync::Mutex::new(None::<String>));

        // Track active transfers so concurrent transfers do not lose cancel
        // visibility/state when one transfer completes before the others.
        let mut outgoing_transfers: std::collections::HashMap<String, (String, f32)> =
            std::collections::HashMap::new();
        let mut incoming_transfers: std::collections::HashMap<String, (String, f32)> =
            std::collections::HashMap::new();
        // Track total file sizes per transfer for aggregate progress calculation
        let mut transfer_sizes: std::collections::HashMap<String, u64> =
            std::collections::HashMap::new();
        // Queue of outgoing transfers that failed due to connection loss, keyed by
        // the destination device IP they were originally sent to. When THAT device
        // reconnects (DeviceFound), its transfers are automatically retried — never
        // to a different peer that merely happens to come online.
        let mut pending_retry: std::collections::HashMap<String, Vec<std::path::PathBuf>> =
            std::collections::HashMap::new();
        // Destination IP per outgoing transfer id (from TransferStarting), so a
        // later failure can queue the retry against the correct recipient.
        let mut transfer_targets: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();

        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                    warn!(
                        "Event receiver lagged — dropped {} event(s). \
                         Consider increasing EVENT_CHANNEL_CAPACITY if this recurs.",
                        count
                    );
                    // Continue receiving; the channel is still usable after a lag.
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    info!("Event channel closed, stopping event loop");
                    break;
                }
            };
            match event {
                ConnectedEvent::DeviceFound(d) => {
                    let dev_ip = d.ip.clone();
                    let dev_port = d.port;
                    let dev_name = d.name.clone();
                    let mut info: DeviceInfo = d.clone().into();
                    info.is_trusted = c_clone.is_device_trusted(&d.id);
                    let is_trusted = info.is_trusted;

                    // If trusted, remove from pending
                    if info.is_trusted {
                        get_pending_pairings().lock_or_recover().remove(&info.id);
                    }

                    let mut store = get_devices_store().lock_or_recover();
                    store.insert(info.id.clone(), info);

                    // Auto-retry any transfers that failed due to connection loss —
                    // only for the device that actually reconnected.
                    let retry_paths: Vec<std::path::PathBuf> =
                        pending_retry.remove(&dev_ip).unwrap_or_default();
                    if !retry_paths.is_empty() {
                        info!(
                            "Device {} reconnected — retrying {} failed transfer(s)",
                            dev_name,
                            retry_paths.len()
                        );
                        let c = c_clone.clone();
                        let ip = dev_ip.clone();
                        let port = dev_port;
                        let dname = dev_name.clone();
                        tokio::spawn(async move {
                            let mut retried = 0usize;
                            if let Ok(ip_addr) = ip.parse::<std::net::IpAddr>() {
                                for path in retry_paths {
                                    match c.send_file(ip_addr, port, path.clone()).await {
                                        Ok(transfer_id) => {
                                            store_transfer_path(transfer_id.clone(), path);
                                            set_active_outgoing_transfer_id(Some(transfer_id));
                                            retried += 1;
                                        }
                                        Err(e) => {
                                            error!(
                                                "Auto-retry failed for {}: {}",
                                                path.display(),
                                                e
                                            );
                                        }
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                                }
                            }
                            if retried > 0 {
                                add_notification(
                                    "Retrying Transfer",
                                    &format!("Retrying {} file(s) to {}", retried, dname),
                                    "",
                                );
                            }
                        });
                    }

                    if d.ip != "0.0.0.0" && is_trusted {
                        save_device_to_settings(
                            d.id.clone(),
                            SavedDeviceInfo {
                                name: d.name.clone(),
                                ip: d.ip.clone(),
                                port: d.port,
                                device_type: d.device_type,
                            },
                        );
                    }
                }
                ConnectedEvent::DeviceLost(id) => {
                    let mut store = get_devices_store().lock_or_recover();
                    if let Some(device) = store.get_mut(&id) {
                        if device.is_trusted {
                            // Keep trusted devices visible as offline
                            device.ip = "0.0.0.0".to_string();
                        } else {
                            store.remove(&id);
                        }
                    }
                }
                ConnectedEvent::TransferStarting {
                    filename,
                    direction,
                    id,
                    total_size,
                    peer_device,
                } => {
                    use connected_core::events::TransferDirection;
                    transfer_sizes.insert(id.clone(), total_size);
                    if direction == TransferDirection::Incoming {
                        incoming_transfers.insert(id.clone(), (filename.clone(), 0.0));
                        get_live_incoming_transfer_ids()
                            .lock_or_recover()
                            .insert(id.clone());
                        set_active_incoming_transfer_id(Some(id.clone()));
                    } else {
                        outgoing_transfers.insert(id.clone(), (filename.clone(), 0.0));
                        get_live_outgoing_transfer_ids()
                            .lock_or_recover()
                            .insert(id.clone());
                        // Remember the destination so a connection-loss retry is
                        // only ever sent back to the same peer (core sets
                        // peer_device to the target IP for outgoing transfers).
                        transfer_targets.insert(id.clone(), peer_device.clone());
                        set_active_outgoing_transfer_id(Some(id.clone()));
                    }
                    *get_transfer_status().lock_or_recover() = TransferStatus::Starting {
                        filename: filename.clone(),
                    };
                    if direction == TransferDirection::Incoming {
                        add_notification(
                            "Transfer Starting",
                            &format!("Receiving {}", filename),
                            "",
                        );
                    }
                }
                ConnectedEvent::TransferProgress {
                    id,
                    bytes_transferred,
                    total_size,
                } => {
                    transfer_sizes.insert(id.clone(), total_size);
                    let percent = if total_size > 0 {
                        (bytes_transferred as f32 / total_size as f32) * 100.0
                    } else {
                        0.0
                    };

                    if let Some((_, last_percent)) = outgoing_transfers.get_mut(&id) {
                        *last_percent = percent;
                        set_active_outgoing_transfer_id(Some(id.clone()));
                    } else if let Some((_, last_percent)) = incoming_transfers.get_mut(&id) {
                        *last_percent = percent;
                        set_active_incoming_transfer_id(Some(id.clone()));
                    }

                    // Show multi-file aggregate when multiple transfers are active
                    let total_count = outgoing_transfers.len() + incoming_transfers.len();
                    let all_transfers: Vec<(&String, &(String, f32))> = outgoing_transfers
                        .iter()
                        .chain(incoming_transfers.iter())
                        .collect();

                    if total_count > 1 {
                        let total_bytes: u64 = all_transfers
                            .iter()
                            .filter_map(|(id, _)| transfer_sizes.get(*id))
                            .sum();
                        let total_sent: u64 = all_transfers
                            .iter()
                            .filter_map(|(id, (_, p))| {
                                transfer_sizes
                                    .get(*id)
                                    .map(|s| (*s as f64 * (*p as f64 / 100.0)) as u64)
                            })
                            .sum();
                        let aggregate_percent = if total_bytes > 0 {
                            (total_sent as f32 / total_bytes as f32) * 100.0
                        } else {
                            0.0
                        };

                        let (current_filename, _) = &all_transfers[0].1;
                        let label = format!(
                            "{}  (file {}/{})",
                            current_filename,
                            all_transfers
                                .iter()
                                .position(|(i, _)| *i == &id)
                                .unwrap_or(0)
                                + 1,
                            total_count
                        );

                        *get_transfer_status().lock_or_recover() = TransferStatus::InProgress {
                            filename: label,
                            percent: aggregate_percent,
                        };
                    } else if let Some((filename, _)) = all_transfers.first() {
                        *get_transfer_status().lock_or_recover() = TransferStatus::InProgress {
                            filename: filename.to_string(),
                            percent,
                        };
                    }
                }
                ConnectedEvent::TransferCompleted { filename, id, .. } => {
                    transfer_sizes.remove(&id);
                    transfer_targets.remove(&id);
                    let was_outgoing = outgoing_transfers.remove(&id).is_some();
                    let was_incoming = incoming_transfers.remove(&id).is_some();
                    get_live_outgoing_transfer_ids()
                        .lock_or_recover()
                        .remove(&id);
                    get_live_incoming_transfer_ids()
                        .lock_or_recover()
                        .remove(&id);

                    if was_outgoing || was_incoming {
                        // Keep active transfer ids aligned with live transfer maps
                        // to avoid stale IDs causing cancel errors.
                        let next_outgoing = outgoing_transfers.keys().next().cloned();
                        let next_incoming = incoming_transfers.keys().next().cloned();
                        set_active_outgoing_transfer_id(next_outgoing);
                        set_active_incoming_transfer_id(next_incoming);
                    }

                    // If there are still transfers running, keep showing one of
                    // them instead of clearing the transfer UI.
                    if !outgoing_transfers.is_empty() || !incoming_transfers.is_empty() {
                        if let Some((next_id, (next_filename, next_percent))) = outgoing_transfers
                            .iter()
                            .next()
                            .or_else(|| incoming_transfers.iter().next())
                        {
                            if outgoing_transfers.contains_key(next_id) {
                                set_active_outgoing_transfer_id(Some(next_id.clone()));
                            } else {
                                set_active_incoming_transfer_id(Some(next_id.clone()));
                            }
                            *get_transfer_status().lock_or_recover() = TransferStatus::InProgress {
                                filename: next_filename.clone(),
                                percent: *next_percent,
                            };
                        }

                        add_notification(
                            "Transfer Complete",
                            &format!("{} finished", filename),
                            "",
                        );

                        continue;
                    }

                    set_active_outgoing_transfer_id(None);
                    set_active_incoming_transfer_id(None);
                    set_transfer_status(TransferStatus::Completed {
                        filename: filename.clone(),
                    });

                    if was_incoming {
                        let download_dir = get_download_directory_setting()
                            .map(PathBuf::from)
                            .or_else(dirs::download_dir)
                            .unwrap_or_else(|| PathBuf::from("."));
                        // The event carries the RAW peer-supplied filename; core only
                        // sanitizes at save time. Never join it into a path unsanitized.
                        let safe_name = connected_core::file_transfer::sanitize_filename(&filename);
                        let received_path = download_dir.join(&safe_name);

                        add_open_file_notification(
                            "Transfer Complete",
                            &format!("{} received. Click to open.", filename),
                            "",
                            &received_path,
                        );
                    } else {
                        add_notification(
                            "Transfer Complete",
                            &format!("{} finished", filename),
                            "",
                        );
                    }
                }
                ConnectedEvent::TransferFailed { error, id, .. } => {
                    transfer_sizes.remove(&id);
                    remove_file_transfer_request(&id);

                    let is_cancelled = is_cancelled_error(&error);

                    let was_outgoing = outgoing_transfers.remove(&id).is_some();
                    let was_incoming = incoming_transfers.remove(&id).is_some();
                    get_live_outgoing_transfer_ids()
                        .lock_or_recover()
                        .remove(&id);
                    get_live_incoming_transfer_ids()
                        .lock_or_recover()
                        .remove(&id);

                    // Queue outgoing transfers that failed due to connection loss for
                    // auto-retry, keyed by their ORIGINAL destination IP.
                    if was_outgoing && !is_cancelled {
                        let err_lower = error.to_lowercase();
                        let is_connection_error = err_lower.contains("timeout")
                            || err_lower.contains("eof")
                            || err_lower.contains("connection")
                            || err_lower.contains("reset")
                            || err_lower.contains("refused")
                            || err_lower.contains("unreachable")
                            || err_lower.contains("aborted");
                        let target_ip = transfer_targets.remove(&id);
                        if is_connection_error && let Some(path) = remove_transfer_path(&id) {
                            // If we never learned the destination (e.g. failure before
                            // TransferStarting), do NOT auto-retry — sending to a guessed
                            // recipient would be a privacy bug.
                            match target_ip {
                                Some(ip) => {
                                    pending_retry.entry(ip).or_default().push(path);
                                    info!(
                                        "Queued transfer {} for auto-retry on reconnect (error: {})",
                                        id, error
                                    );
                                }
                                None => {
                                    warn!(
                                        "Transfer {} failed with connection error but no known \
                                         destination; skipping auto-retry",
                                        id
                                    );
                                    add_notification("Transfer Failed", &error, "");
                                }
                            }
                        } else if !is_connection_error && target_ip.is_some() {
                            transfer_targets.remove(&id);
                        }
                    } else {
                        transfer_targets.remove(&id);
                    }

                    if was_outgoing || was_incoming {
                        // Keep active transfer ids aligned with live transfer maps
                        // to avoid stale IDs causing cancel errors.
                        let next_outgoing = outgoing_transfers.keys().next().cloned();
                        let next_incoming = incoming_transfers.keys().next().cloned();
                        set_active_outgoing_transfer_id(next_outgoing);
                        set_active_incoming_transfer_id(next_incoming);
                    }

                    // If another transfer is still active, keep it visible and cancellable.
                    if !outgoing_transfers.is_empty() || !incoming_transfers.is_empty() {
                        if let Some((next_id, (next_filename, next_percent))) = outgoing_transfers
                            .iter()
                            .next()
                            .or_else(|| incoming_transfers.iter().next())
                        {
                            if outgoing_transfers.contains_key(next_id) {
                                set_active_outgoing_transfer_id(Some(next_id.clone()));
                            } else {
                                set_active_incoming_transfer_id(Some(next_id.clone()));
                            }
                            *get_transfer_status().lock_or_recover() = TransferStatus::InProgress {
                                filename: next_filename.clone(),
                                percent: *next_percent,
                            };
                        }

                        if !is_cancelled {
                            add_notification("Transfer Failed", &error, "");
                        }

                        continue;
                    }

                    set_active_outgoing_transfer_id(None);
                    set_active_incoming_transfer_id(None);
                    if is_cancelled {
                        set_transfer_status(TransferStatus::Cancelled {
                            filename: String::from("File transfer"),
                        });
                    } else {
                        set_transfer_status(TransferStatus::Failed {
                            error: error.clone(),
                        });
                        add_notification("Transfer Failed", &error, "");
                    }
                }
                ConnectedEvent::ClipboardReceived {
                    content,
                    from_device,
                } => {
                    // Clipboard writes are synchronous OS IPC and can block
                    // indefinitely (e.g. a stalled clipboard owner on X11/Wayland);
                    // keep them off the shared event loop.
                    let clip = content.clone();
                    tokio::task::spawn_blocking(move || set_system_clipboard(&clip));
                    *get_last_clipboard().lock_or_recover() = content.clone();
                    // Store the remote content to prevent echo loops
                    set_last_remote_clipboard_content(content.clone());
                    *get_last_remote_update().lock_or_recover() = Instant::now();
                    add_notification("Clipboard", &format!("Received from {}", from_device), "");
                }
                ConnectedEvent::Error(msg) => {
                    error!("System error: {}", msg);
                }
                ConnectedEvent::PairingRequest {
                    device_name,
                    fingerprint,
                    device_id,
                } => {
                    if !*get_pairing_mode_state().lock_or_recover()
                        && !c_clone.is_fingerprint_trusted(&fingerprint)
                    {
                        info!(
                            "Auto-rejecting pairing request while pairing mode is disabled: {} ({})",
                            device_name, device_id
                        );
                        let c_reject = c_clone.clone();
                        let fp = fingerprint.clone();
                        tokio::spawn(async move {
                            // Fingerprint-keyed: a claimed device_id is
                            // duplicate-able; the prompt's fingerprint is the
                            // authenticated identity the user is being shown.
                            if let Err(e) = c_reject.reject_pairing_fingerprint(&fp).await {
                                warn!("Failed to auto-reject pairing request: {}", e);
                            }
                        });
                        continue;
                    }

                    // Check if the connecting peer's *authenticated fingerprint*
                    // is already trusted. Security: keying this on the claimed
                    // device_id instead would let any LAN impostor that claims a
                    // paired device's id silently ride this auto-accept path
                    // (the impostor's own Handshake creates a valid pending
                    // pairing request). The fingerprint can only be trusted if
                    // the user approved it.
                    if c_clone.is_fingerprint_trusted(&fingerprint) {
                        info!(
                            "Auto-accepting pairing request from trusted device: {} ({})",
                            device_name, fingerprint
                        );
                        // Send confirmation directly
                        let c_trust = c_clone.clone();
                        let d_id = device_id.clone();
                        tokio::spawn(async move {
                            // We need the IP to send confirmation. Since we received a request,
                            // the device should be in discovered list (connected source).
                            let devices = c_trust.get_discovered_devices();
                            if let Some(d) = devices.iter().find(|d| d.id == d_id)
                                && let Some(ip) = d.ip_addr()
                                && let Err(e) = c_trust.send_trust_confirmation(ip, d.port).await
                            {
                                warn!("Failed to send trust confirmation: {}", e);
                            }
                        });
                        continue;
                    }

                    // Deduplicate requests
                    let mut requests = get_pairing_requests().lock_or_recover();
                    if !requests.iter().any(|r| r.fingerprint == fingerprint) {
                        add_actionable_notification(
                            "Pairing Request",
                            &format!("{} wants to connect.", device_name),
                            "",
                        );
                        requests.push(PairingRequest {
                            fingerprint,
                            device_name,
                            device_id,
                        });
                        drop(requests);
                        notify_ui_state_changed();
                    }
                }
                ConnectedEvent::PairingRejected {
                    device_name,
                    device_id,
                    reason,
                    fingerprint,
                } => {
                    add_notification(
                        "Pairing Update",
                        &format!("Pairing {} by {}", reason, device_name),
                        "",
                    );
                    get_pending_pairings().lock_or_recover().remove(&device_id);
                    // Security: only drop the prompt whose fingerprint matches
                    // the rejecting connection. The other event fields are
                    // peer-claimed metadata a LAN impostor can spoof; removing
                    // prompts by claimed device_id would let it hide the
                    // genuine request (prompt theft) while a real pairing is
                    // still pending.
                    get_pairing_requests()
                        .lock_or_recover()
                        .retain(|r| r.fingerprint != fingerprint);
                    notify_ui_state_changed();
                }
                ConnectedEvent::PairingModeChanged(enabled) => {
                    info!("Pairing mode changed: {}", enabled);
                    set_pairing_mode_state(enabled);
                }
                ConnectedEvent::DeviceUnpaired {
                    device_id,
                    device_name,
                } => {
                    // Update local store - device is no longer trusted
                    {
                        let mut store = get_devices_store().lock_or_recover();
                        if let Some(d) = store.get_mut(&device_id) {
                            d.is_trusted = false;
                        }
                    }

                    remove_device_from_settings(&device_id);

                    // If device is not discovered (offline), remove it from UI
                    let is_discovered = c_clone
                        .get_discovered_devices()
                        .iter()
                        .any(|d| d.id == device_id);
                    if !is_discovered {
                        let mut store = get_devices_store().lock_or_recover();
                        store.remove(&device_id);
                    }

                    add_notification(
                        "Device Disconnected",
                        &format!("You were unpaired from {}", device_name),
                        "",
                    );
                }
                ConnectedEvent::TransferRequest {
                    id,
                    filename,
                    size,
                    from_device,
                    from_fingerprint,
                } => {
                    // Check disk space before accepting
                    if let Err(msg) = check_disk_space(size) {
                        warn!(
                            "Rejecting transfer {} from {}: {}",
                            filename, from_device, msg
                        );
                        let _ = c_clone.reject_file_transfer(&id);
                        add_notification("Transfer Rejected", &msg, "");
                        *get_transfer_status().lock_or_recover() = TransferStatus::Idle;
                        continue;
                    }

                    if is_auto_accept_enabled(&from_fingerprint) {
                        info!("Auto-accepting transfer {} from {}", filename, from_device);
                        if let Err(e) = c_clone.accept_file_transfer(&id) {
                            error!("Failed to auto-accept transfer: {}", e);
                        }
                    } else {
                        *get_transfer_status().lock_or_recover() = TransferStatus::Pending {
                            transfer_id: id.clone(),
                            filename: filename.clone(),
                            from_device: from_device.clone(),
                        };

                        add_actionable_notification(
                            "File Transfer Request",
                            &format!(
                                "{} wants to send {} ({} bytes)",
                                from_device, filename, size
                            ),
                            "",
                        );
                        // Store the request for UI to display
                        add_file_transfer_request(FileTransferRequest {
                            id: id.clone(),
                            filename,
                            size,
                            from_device,
                            from_fingerprint,
                            timestamp: Instant::now(),
                        });
                    }
                }
                ConnectedEvent::MediaControl { from_device, event } => {
                    info!("EVENT: Received MediaControl event from {}", from_device);
                    // Only process if media control is enabled locally
                    if *get_media_enabled().lock_or_recover() {
                        match event {
                            MediaControlMessage::Command(cmd) => {
                                info!("COMMAND: Executing {:?} from {}", cmd, from_device);

                                // Execute command via MPRIS with manual scan
                                #[cfg(target_os = "linux")]
                                let _last_player_identity = last_player_identity.clone();
                                #[cfg(target_os = "windows")]
                                let runtime_handle = tokio::runtime::Handle::current();
                                tokio::task::spawn_blocking(move || {
                                    #[cfg(target_os = "linux")]
                                    {
                                        let last_identity = _last_player_identity.clone();
                                        use mpris::Player;

                                        // Volume commands are system-level and don't need
                                        // a media player.  Handle them via pactl before
                                        // the MPRIS lookup so they work even when no
                                        // player is running (matching the Windows path).
                                        match cmd {
                                            MediaCommand::VolumeUp => {
                                                let _ = std::process::Command::new("pactl")
                                                    .args([
                                                        "set-sink-volume",
                                                        "@DEFAULT_SINK@",
                                                        "+5%",
                                                    ])
                                                    .spawn();
                                                return;
                                            }
                                            MediaCommand::VolumeDown => {
                                                let _ = std::process::Command::new("pactl")
                                                    .args([
                                                        "set-sink-volume",
                                                        "@DEFAULT_SINK@",
                                                        "-5%",
                                                    ])
                                                    .spawn();
                                                return;
                                            }
                                            MediaCommand::Mute => {
                                                let _ = std::process::Command::new("pactl")
                                                    .args([
                                                        "set-sink-mute",
                                                        "@DEFAULT_SINK@",
                                                        "toggle",
                                                    ])
                                                    .spawn();
                                                return;
                                            }
                                            _ => {} // Playback commands need MPRIS below
                                        }

                                        // Use single PlayerFinder connection — avoids N DBus connections per tick (was 1 per player)
                                        let finder = match mpris::PlayerFinder::new() {
                                            Ok(f) => f,
                                            Err(_) => {
                                                warn!("Could not get MPRIS PlayerFinder");
                                                return;
                                            }
                                        };

                                        let last_id = last_identity.lock_or_recover().clone();

                                        let mut playing_player: Option<Player> = None;

                                        let mut preferred_player: Option<Player> = None;

                                        let mut generic_paused: Option<Player> = None;

                                        let mut generic_any: Option<Player> = None;
                                        let self_bus_name = bus_name();

                                        for player in finder.find_all().unwrap_or_default() {
                                            // Skip our own proxy player: it echoes the
                                            // phone's media, so a command sent to it
                                            // would bounce back to the phone instead of
                                            // reaching a local player (e.g. Firefox).
                                            if player.bus_name() == self_bus_name.as_str() {
                                                continue;
                                            }

                                            let identity = player.identity().to_string();

                                            let is_last = last_id.as_ref() == Some(&identity);

                                            match player.get_playback_status() {
                                                Ok(status) => match status {
                                                    PlaybackStatus::Playing => {
                                                        playing_player = Some(player);

                                                        break;
                                                    }

                                                    PlaybackStatus::Paused => {
                                                        if is_last {
                                                            preferred_player = Some(player);
                                                        } else if generic_paused.is_none() {
                                                            generic_paused = Some(player);
                                                        }
                                                    }

                                                    _ => {
                                                        if is_last {
                                                            preferred_player = Some(player);
                                                        } else if generic_any.is_none() {
                                                            generic_any = Some(player);
                                                        }
                                                    }
                                                },
                                                _ => {
                                                    if is_last {
                                                        preferred_player = Some(player);
                                                    } else if generic_any.is_none() {
                                                        generic_any = Some(player);
                                                    }
                                                }
                                            }
                                        }

                                        let target_player = playing_player
                                            .or(preferred_player)
                                            .or(generic_paused)
                                            .or(generic_any);

                                        if let Some(player) = target_player {
                                            // Update last identity

                                            *last_identity.lock_or_recover() =
                                                Some(player.identity().to_string());

                                            info!(
                                                "MPRIS: Controlling player: {}",
                                                player.identity()
                                            );

                                            let res = match cmd {
                                                MediaCommand::Play => {
                                                    player.checked_play().map(|_| ())
                                                }
                                                MediaCommand::Pause => {
                                                    player.checked_pause().map(|_| ())
                                                }
                                                MediaCommand::PlayPause => {
                                                    player.checked_play_pause().map(|_| ())
                                                }
                                                MediaCommand::Next => {
                                                    player.checked_next().map(|_| ())
                                                }
                                                MediaCommand::Previous => {
                                                    player.checked_previous().map(|_| ())
                                                }
                                                MediaCommand::Stop => {
                                                    player.checked_stop().map(|_| ())
                                                }
                                                // Volume commands are handled above via
                                                // pactl before the MPRIS lookup.
                                                MediaCommand::VolumeUp
                                                | MediaCommand::VolumeDown
                                                | MediaCommand::Mute => Ok(()),
                                            };

                                            if let Err(e) = res {
                                                warn!("MPRIS Command Error: {}", e);
                                            }
                                        } else {
                                            warn!("No controllable media player found");
                                        }
                                    }
                                    #[cfg(target_os = "macos")]
                                    {
                                        if let Err(e) = crate::macos_media::control_media(cmd) {
                                            warn!("macOS Media Control Error: {}", e);
                                            add_notification("Media Control", &e, "");
                                        }
                                    }
                                    #[cfg(target_os = "windows")]
                                    {
                                        use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager;

                                        async fn control_media_windows(
                                            cmd: MediaCommand,
                                        ) -> windows::core::Result<()>
                                        {
                                            match cmd {
                                                MediaCommand::VolumeUp
                                                | MediaCommand::VolumeDown
                                                | MediaCommand::Mute => {
                                                    // Use system volume control since SMTC doesn't have volume.
                                                    // Mute was previously routed to SMTC where it silently did
                                                    // nothing, leaving windows_audio's working mute-toggle dead code.
                                                    return crate::windows_audio::control_system_volume(cmd);
                                                }
                                                _ => {
                                                    // Use SMTC for playback control
                                                    let manager: GlobalSystemMediaTransportControlsSessionManager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.await?;
                                                    let session = manager.GetCurrentSession()?;

                                                    match cmd {
                                                        MediaCommand::Play => {
                                                            session.TryPlayAsync()?.await?;
                                                        }
                                                        MediaCommand::Pause => {
                                                            session.TryPauseAsync()?.await?;
                                                        }
                                                        MediaCommand::PlayPause => {
                                                            session
                                                                .TryTogglePlayPauseAsync()?
                                                                .await?;
                                                        }
                                                        MediaCommand::Next => {
                                                            session.TrySkipNextAsync()?.await?;
                                                        }
                                                        MediaCommand::Previous => {
                                                            session.TrySkipPreviousAsync()?.await?;
                                                        }
                                                        MediaCommand::Stop => {
                                                            session.TryStopAsync()?.await?;
                                                        }
                                                        MediaCommand::VolumeUp
                                                        | MediaCommand::VolumeDown
                                                        | MediaCommand::Mute => {}
                                                    }
                                                }
                                            }
                                            Ok(())
                                        }

                                        if let Err(e) =
                                            runtime_handle.block_on(control_media_windows(cmd))
                                        {
                                            warn!("Windows Media Control Error: {}", e);
                                            let error_msg = match e.code().0 {
                                                // ERROR_INVALID_STATE - no media session available
                                                -2147024809 => {
                                                    "No media is currently playing".to_string()
                                                }
                                                // ERROR_NOT_FOUND - no active media session
                                                -2147023728 => "No media player found".to_string(),
                                                // E_ACCESSDENIED - no permission for audio
                                                -2147024891 => {
                                                    "No permission to control audio".to_string()
                                                }
                                                // E_FAIL - generic failure
                                                _ => format!("Media control failed ({})", e),
                                            };
                                            add_notification("Media Control", &error_msg, "");
                                        }
                                    }
                                    #[cfg(not(any(
                                        target_os = "linux",
                                        target_os = "macos",
                                        target_os = "windows"
                                    )))]
                                    {
                                        warn!("Media control not implemented for this OS");
                                    }
                                });
                            }

                            MediaControlMessage::StateUpdate(state) => {
                                info!(
                                    "STATE: Remote state update from {}: {:?}",
                                    from_device, state.title
                                );

                                // Find device ID by name (preferring a reachable
                                // entry: offline ghosts share the same name)
                                let device_id = find_device_id_by_name(&from_device)
                                    .unwrap_or_else(|| "unknown".to_string());

                                let state_for_mpris = state.clone();
                                *get_last_remote_media_device_id().lock_or_recover() =
                                    Some(device_id.clone());
                                *get_current_media().lock_or_recover() = Some(RemoteMedia {
                                    state,
                                    source_device_id: device_id,
                                });

                                send_mpris_update(MprisUpdate {
                                    title: state_for_mpris.title,
                                    artist: state_for_mpris.artist,
                                    album: state_for_mpris.album,
                                    playing: state_for_mpris.playing,
                                });
                            }
                        }
                    } else {
                        warn!("IGNORED: Media control is disabled in settings");
                    }
                }
                ConnectedEvent::RemoteCommand { from_device, event } => {
                    info!("EVENT: Received RemoteCommand event from {}", from_device);
                    // Only process if remote commands are enabled locally.
                    if *get_remote_commands_enabled().lock_or_recover() {
                        let connected_core::RemoteCommandMessage::Command(cmd) = event;
                        info!("COMMAND: Executing {:?} from {}", cmd, from_device);
                        if let connected_core::RemoteCommand::OpenUrl(ref url) = cmd {
                            add_notification(
                                "Opening Link",
                                &format!("Opening link on desktop from {}: {}", from_device, url),
                                "",
                            );
                        }
                        tokio::task::spawn_blocking(move || {
                            crate::remote_commands::execute_remote_command(cmd);
                        });
                    } else {
                        warn!("IGNORED: Remote commands are disabled in settings");
                    }
                }
                ConnectedEvent::Telephony {
                    from_device,
                    from_ip,
                    from_port,
                    message,
                } => {
                    info!(
                        "Received telephony event from {}: {:?}",
                        from_device, message
                    );
                    use connected_core::TelephonyMessage;
                    match message {
                        TelephonyMessage::ContactsSyncResponse { contacts } => {
                            set_phone_contacts(contacts);
                            mark_contacts_synced();
                            // Silent sync - no notification needed
                        }
                        TelephonyMessage::ConversationsSyncResponse { conversations } => {
                            set_phone_conversations(conversations);
                            mark_messages_synced();
                            // Silent sync - no notification needed
                        }
                        TelephonyMessage::MessagesResponse {
                            thread_id,
                            messages,
                        } => {
                            info!(
                                "MessagesResponse received: thread_id={}, count={}",
                                thread_id,
                                messages.len()
                            );
                            if let Some(latest) =
                                messages.iter().max_by_key(|m| m.timestamp).cloned()
                            {
                                let mut convos = get_phone_conversations().lock_or_recover();
                                if let Some(convo) = convos.iter_mut().find(|c| c.id == thread_id) {
                                    convo.last_message = Some(latest.body.clone());
                                    convo.last_timestamp = latest.timestamp;
                                }
                                convos.sort_by_key(|b| std::cmp::Reverse(b.last_timestamp));
                            }
                            set_phone_messages(thread_id, messages);
                            // Silent load - no notification needed
                        }
                        TelephonyMessage::NewSmsNotification { message } => {
                            info!(
                                "NewSmsNotification received: thread_id={}, from={}",
                                message.thread_id, message.address
                            );
                            let log_preview = {
                                let mut iter = message.body.chars();
                                let mut s: String = iter.by_ref().take(30).collect();
                                if iter.next().is_some() {
                                    s.push_str("...");
                                }
                                s
                            };
                            info!(
                                "NEW SMS NOTIFICATION: from={}, body={}",
                                message.address, log_preview
                            );
                            let sender = message
                                .contact_name
                                .clone()
                                .unwrap_or(message.address.clone());
                            let preview = {
                                let mut iter = message.body.chars();
                                let mut s: String = iter.by_ref().take(50).collect();
                                if iter.next().is_some() {
                                    s.push_str("...");
                                }
                                s
                            };
                            let thread_id = message.thread_id.clone();
                            let msg_timestamp = message.timestamp;
                            let msg_body = message.body.clone();
                            let msg_address = message.address.clone();
                            let msg_contact = message.contact_name.clone();

                            // Add to existing messages for this thread (or create thread)
                            {
                                let mut msgs = get_phone_messages().lock_or_recover();
                                if let Some(thread_msgs) = msgs.get_mut(&thread_id) {
                                    thread_msgs.push(message.clone());
                                } else {
                                    msgs.insert(thread_id.clone(), vec![message.clone()]);
                                }
                            }

                            // Update conversation list with new message
                            {
                                let mut convos = get_phone_conversations().lock_or_recover();

                                // Helper to normalize phone numbers for comparison
                                let normalize_phone = |s: &str| -> String {
                                    s.chars().filter(|c| c.is_ascii_digit()).collect()
                                };
                                let normalized_address = normalize_phone(&msg_address);

                                // Find conversation by thread_id first, then by phone address
                                let existing_convo = convos.iter_mut().find(|c| {
                                    c.id == thread_id
                                        || c.addresses
                                            .iter()
                                            .any(|a| normalize_phone(a) == normalized_address)
                                });

                                if let Some(convo) = existing_convo {
                                    // Update existing conversation
                                    convo.last_message = Some(msg_body.clone());
                                    convo.last_timestamp = msg_timestamp;
                                    convo.unread_count += 1;
                                } else {
                                    // Create new conversation entry
                                    use connected_core::telephony::Conversation;
                                    let new_convo = Conversation {
                                        id: thread_id.clone(),
                                        addresses: vec![msg_address],
                                        contact_names: msg_contact
                                            .map(|n| vec![n])
                                            .unwrap_or_default(),
                                        last_message: Some(msg_body.clone()),
                                        last_timestamp: msg_timestamp,
                                        unread_count: 1,
                                    };
                                    convos.push(new_convo);
                                }
                                // Sort by timestamp descending
                                convos.sort_by_key(|b| std::cmp::Reverse(b.last_timestamp));
                            }

                            *get_phone_data_update().lock_or_recover() = std::time::Instant::now();
                            info!("Adding notification for SMS from: {}", sender);
                            add_notification(
                                "New SMS",
                                &format!("From {}: {}", sender, preview),
                                "",
                            );
                            info!("Notification added successfully");

                            if get_auto_sync_messages()
                                && let Ok(ip_addr) = from_ip.parse()
                            {
                                let msg = TelephonyMessage::MessagesRequest {
                                    thread_id: thread_id.clone(),
                                    limit: 200,
                                    before_timestamp: None,
                                };
                                let c = c_clone.clone();
                                tokio::spawn(async move {
                                    let _ = c.send_telephony(ip_addr, from_port, msg).await;
                                });
                            }
                        }
                        TelephonyMessage::CallLogResponse { entries } => {
                            set_phone_call_log(entries);
                            mark_calls_synced();
                            // Silent sync - no notification needed
                        }
                        // Remote call control is not supported (Play policy:
                        // SMS + call-history sync only, outgoing calls via
                        // system dialer). `ActiveCallUpdate` is ignored to keep
                        // old-protocol peers from popping dead Answer/End UI.
                        TelephonyMessage::ActiveCallUpdate { .. } => {}
                        // `CallAction` is never sent by this client anymore;
                        // ignore inbound call-control messages for the same reason.
                        TelephonyMessage::CallAction { .. } => {}
                        _ => {
                            // Other telephony messages (requests, etc.)
                        }
                    }
                }
                ConnectedEvent::RemoteInput {
                    session_id,
                    from_device,
                    events,
                } => {
                    crate::remote_input::handle_events(session_id, &from_device, events);
                }
                ConnectedEvent::RemoteInputSessionStarted {
                    session_id,
                    from_device,
                } => {
                    info!("Remote-input session started from {}", from_device);
                    crate::remote_input::session_started(session_id, &from_device);
                }
                ConnectedEvent::RemoteInputSessionEnded {
                    session_id,
                    from_device,
                } => {
                    debug!("Remote-input session ended from {}", from_device);
                    crate::remote_input::session_ended(session_id);
                }
            }
        }
    });
}

async fn start_core(name: String) -> Option<Arc<ConnectedClient>> {
    let device_type = if cfg!(target_os = "linux") {
        DeviceType::Linux
    } else if cfg!(target_os = "windows") {
        DeviceType::Windows
    } else if cfg!(target_os = "macos") {
        DeviceType::MacOS
    } else {
        DeviceType::Unknown
    };

    // Use default persistence path (None -> ~/.config/connected)
    // Use new_with_bind_all to listen on all interfaces (0.0.0.0).
    // This is crucial for Windows/Linux with multiple interfaces (WSL, Docker, etc.)
    // to ensure we receive traffic regardless of which IP was advertised.
    // Bind the stable DEFAULT_QUIC_PORT (with automatic fallback) instead of an
    // ephemeral port so host firewall rules (ufw/firewalld/Windows Firewall)
    // survive restarts. Peers learn the actual port via mDNS.
    match ConnectedClient::new_with_bind_all(
        name.clone(),
        device_type,
        connected_core::DEFAULT_QUIC_PORT,
        None,
    )
    .await
    {
        Ok(c) => {
            info!("Core initialized");
            // Log the actual bound port plus the firewall command for it.
            // Discovery (mDNS) works even when the host firewall drops QUIC
            // traffic, which otherwise looks like "devices pair but commands
            // time out". Make the fix greppable in logs.
            {
                let port = c.local_device().port;
                info!(
                    "Listening for peers on UDP port {}. If phones see this device but commands/timeouts fail, allow inbound UDP: `sudo ufw allow {}/udp` (UFW) or open UDP {} in firewalld/Windows Firewall.",
                    port, port, port
                );
            }

            // Mark SDK as initialized and discovery as active
            set_sdk_initialized(true);
            set_discovery_active(true);

            // Register Filesystem Provider
            c.register_filesystem_provider(Box::new(DesktopFilesystemProvider::new()));

            // Spawn event loop
            spawn_event_loop(c.clone(), c.subscribe());

            // Re-fetch any devices discovered during startup.
            // Between start_listening/browse and spawn_event_loop subscribing,
            // DeviceFound events hit a broadcast channel with no subscribers and
            // are silently dropped. Repopulate the store from what the discovery
            // layer already knows about (matches Android FFI's start_discovery pattern).
            for d in c.get_discovered_devices() {
                let mut info: DeviceInfo = d.into();
                info.is_trusted = c.is_device_trusted(&info.id);
                if info.is_trusted {
                    get_pending_pairings().lock_or_recover().remove(&info.id);
                }
                get_devices_store()
                    .lock_or_recover()
                    .insert(info.id.clone(), info);
            }

            // Add trusted devices that are currently offline (not discovered via mDNS).
            // These are shown in a separate "Offline" section so users can manage them
            // (unpair) without waiting for the device to reconnect.
            {
                let saved = get_saved_devices_setting();
                let store = get_devices_store().lock_or_recover();
                let missing: Vec<_> = saved
                    .iter()
                    .filter(|(device_id, info)| {
                        !store.contains_key(*device_id) && info.ip != "0.0.0.0"
                    })
                    .filter(|(device_id, _)| c.is_device_trusted(device_id))
                    .map(|(device_id, info)| {
                        (
                            device_id.clone(),
                            DeviceInfo {
                                id: device_id.clone(),
                                name: info.name.clone(),
                                ip: "0.0.0.0".to_string(),
                                port: info.port,
                                device_type: info.device_type,
                                is_trusted: true,
                                is_pending: false,
                            },
                        )
                    })
                    .collect();
                drop(store);
                let mut store = get_devices_store().lock_or_recover();
                for (device_id, device) in missing {
                    store.insert(device_id, device);
                }
            }

            Some(c)
        }
        Err(e) => {
            error!("Failed to init: {}", e);
            add_notification("Init Failed", &e.to_string(), "");
            None
        }
    }
}

pub async fn app_controller(mut rx: UnboundedReceiver<AppAction>) {
    let mut client: Option<Arc<ConnectedClient>> = None;
    let mut clipboard_monitor: Option<tokio::task::JoinHandle<()>> = None;

    while let Some(action) = rx.recv().await {
        match action {
            AppAction::Init => {
                if client.is_some() {
                    continue;
                }
                let name = get_device_name_setting().unwrap_or_else(get_hostname);
                client = start_core(name).await;
                if let Some(c) = &client {
                    if let Some(handle) = clipboard_monitor.take() {
                        handle.abort();
                    }
                    clipboard_monitor = Some(spawn_clipboard_monitor(c.clone()));
                    c.set_pairing_mode_persistent(get_pairing_mode_enabled_setting());
                    c.set_remote_input_enabled(get_remote_input_enabled_setting());
                }
                // Apply saved download directory to core
                if let Some(c) = &client
                    && let Some(dir) = get_download_directory_setting()
                {
                    if let Err(e) = c.set_download_dir(PathBuf::from(&dir)) {
                        error!("Failed to apply saved download directory: {}", e);
                    } else {
                        info!("Applied saved download directory: {}", dir);
                    }
                }

                let actual_autostart = crate::autostart::is_enabled();
                let saved_autostart = get_autostart_enabled_setting();
                if actual_autostart
                    && saved_autostart
                    && let Err(e) = crate::autostart::set_enabled(true).await
                {
                    error!("Failed to refresh autostart entry: {}", e);
                }
                if actual_autostart != saved_autostart {
                    set_autostart_enabled_setting(actual_autostart);
                }
            }
            AppAction::RenameDevice { new_name } => {
                set_device_name_setting(new_name.clone());
                if let Some(c) = &client
                    && let Err(e) = c.rename_local_device(new_name)
                {
                    error!("Failed to rename local device: {}", e);
                }
            }
            AppAction::SendFile { ip, port, paths } => {
                if let Some(c) = &client {
                    if ip == "0.0.0.0" {
                        add_notification(
                            "Offline Mode",
                            "Offline transfer not supported. Connect to same network.",
                            "",
                        );
                        continue;
                    }
                    let c = c.clone();
                    let ip_clone = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_clone.parse() {
                            for path in paths {
                                let path_buf = PathBuf::from(&path);
                                match c.send_file(ip_addr, port, path_buf.clone()).await {
                                    Ok(transfer_id) => {
                                        store_transfer_path(transfer_id.clone(), path_buf);
                                        set_active_outgoing_transfer_id(Some(transfer_id));
                                    }
                                    Err(e) => {
                                        error!("Failed to start file transfer: {}", e);
                                    }
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            }
                        }
                    });
                }
            }
            AppAction::SendClipboard { ip, port, text } => {
                if let Some(c) = &client {
                    if ip == "0.0.0.0" {
                        add_notification(
                            "Offline Mode",
                            "Offline transfer not supported. Connect to same network.",
                            "",
                        );
                        continue;
                    }
                    debug!(
                        "Clipboard send requested to {}:{} (len: {})",
                        ip,
                        port,
                        text.len()
                    );
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            match c.send_clipboard(ip_addr, port, text).await {
                                Ok(()) => {
                                    debug!("Clipboard send succeeded to {}:{}", ip_addr, port);
                                }
                                Err(e) => {
                                    warn!("Clipboard send failed to {}:{}: {}", ip_addr, port, e);
                                }
                            }
                        } else {
                            warn!("Clipboard send skipped: invalid IP {}", ip);
                        }
                    });
                }
            }
            AppAction::SetClipboardSync(_enabled) => {
                // Handled in main loop for state sync, here we just ack
            }
            AppAction::SetRemoteInputEnabled(enabled) => {
                if let Some(c) = &client {
                    c.set_remote_input_enabled(enabled);
                }
                if !enabled {
                    crate::remote_input::disable();
                }
            }
            AppAction::PairWithDevice { ip, port } => {
                if let Some(c) = &client {
                    let c = c.clone();

                    if ip == "0.0.0.0" {
                        add_notification(
                            "Offline Mode",
                            "Offline pairing not yet supported on Linux. Please connect devices to the same network or use Hotspot.",
                            "",
                        );
                        warn!("Offline pairing requested but not implemented for Linux");
                        continue;
                    }

                    // Find device ID by IP/Port to add to pending
                    let device_id = {
                        let store = get_devices_store().lock_or_recover();
                        store
                            .values()
                            .find(|d| d.ip == ip && d.port == port)
                            .map(|d| d.id.clone())
                    };

                    if let Some(did) = device_id.clone() {
                        get_pending_pairings().lock_or_recover().insert(did);
                    }

                    let ip_clone = ip.clone();
                    let device_id_for_cleanup = device_id;

                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_clone.parse() {
                            // send_handshake now automatically enables pairing mode with timeout
                            match c.send_handshake(ip_addr, port).await {
                                Ok(()) => {
                                    add_notification(
                                        "Paired",
                                        "Successfully paired with device",
                                        "",
                                    );
                                    // Remove from pending on success
                                    if let Some(did) = device_id_for_cleanup {
                                        get_pending_pairings().lock_or_recover().remove(&did);
                                    }
                                }
                                Err(e) => {
                                    error!("Failed to send handshake: {}", e);
                                    // Suppress notification if rejected/cancelled, as events or the local UI handle it.
                                    let error = e.to_string();
                                    let lower = error.to_lowercase();
                                    if !lower.contains("rejected")
                                        && !lower.contains("cancelled")
                                        && !lower.contains("canceled")
                                    {
                                        add_notification("Pairing Failed", &e.to_string(), "");
                                    }
                                    // Remove from pending on failure
                                    if let Some(did) = device_id_for_cleanup {
                                        get_pending_pairings().lock_or_recover().remove(&did);
                                    }
                                }
                            }
                        }
                    });
                }
            }
            AppAction::TrustDevice {
                fingerprint,
                name,
                device_id,
            } => {
                if let Some(c) = &client {
                    match c.trust_device(fingerprint.clone(), Some(device_id.clone()), name.clone())
                    {
                        Err(e) => {
                            error!("Failed to trust: {}", e);
                            add_notification("Trust Failed", &e.to_string(), "");
                        }
                        _ => {
                            // Remove from pairing requests
                            {
                                let mut requests = get_pairing_requests().lock_or_recover();
                                requests.retain(|r| r.fingerprint != fingerprint);
                            }
                            notify_ui_state_changed();

                            // Update device trust status in store
                            {
                                let mut store = get_devices_store().lock_or_recover();
                                if let Some(d) = store.get_mut(&device_id) {
                                    d.is_trusted = true;
                                }
                            }

                            add_notification("Paired", "Device trusted successfully", "");

                            // Send trust confirmation (HandshakeAck) to the other device
                            // This is NOT a new handshake - it confirms we accepted their pairing request
                            let c_clone = c.clone();
                            let did = device_id.clone();
                            tokio::spawn(async move {
                                let devices = c_clone.get_discovered_devices();
                                if let Some(d) = devices.iter().find(|d| d.id == did)
                                    && let Some(ip) = d.ip_addr()
                                    && let Err(e) =
                                        c_clone.send_trust_confirmation(ip, d.port).await
                                {
                                    warn!("Failed to send trust confirmation: {}", e);
                                }
                            });
                        }
                    }
                }
            }
            AppAction::CancelPairing { device_id } => {
                get_pending_pairings().lock_or_recover().remove(&device_id);

                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Err(e) = c.cancel_pairing(&device_id).await {
                            warn!("Failed to cancel pairing with {}: {}", device_id, e);
                        }
                    });
                }
            }
            AppAction::RejectDevice { fingerprint } => {
                if let Some(c) = &client {
                    // Remove from pairing requests
                    {
                        let mut requests = get_pairing_requests().lock_or_recover();
                        requests.retain(|r| r.fingerprint != fingerprint);
                    }
                    notify_ui_state_changed();

                    info!("Rejecting device pairing request: {}", fingerprint);
                    let c = c.clone();
                    let fp = fingerprint.clone();
                    tokio::spawn(async move {
                        // Fingerprint-keyed rejection targets exactly the
                        // request shown to the user.
                        if let Err(e) = c.reject_pairing_fingerprint(&fp).await {
                            warn!("Failed to reject pairing request: {}", e);
                        }
                    });
                }
            }
            AppAction::UnpairDevice { device_id } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let did = device_id.clone();
                    tokio::spawn(async move {
                        match c.unpair_device_by_id(&did).await {
                            Err(e) => {
                                error!("Failed to unpair: {}", e);
                                add_notification("Unpair Failed", &e.to_string(), "");
                            }
                            Ok(_) => {
                                // Core emits event, event loop handles UI update
                            }
                        }
                    });
                }
            }
            AppAction::SetPairingMode(enabled) => {
                set_pairing_mode_enabled_setting(enabled);
                if let Some(c) = &client {
                    c.set_pairing_mode_persistent(enabled);
                }
                // Persist the user's choice; previously it reset to "on" on
                // every launch, silently re-enabling discoverability.
                set_pairing_mode_enabled_setting(enabled);
            }
            AppAction::AcceptFileTransfer { transfer_id } => {
                if let Some(c) = &client {
                    // Remove from pending requests
                    remove_file_transfer_request(&transfer_id);

                    let mut status = get_transfer_status().lock_or_recover();
                    if let TransferStatus::Pending {
                        transfer_id: pending_id,
                        ..
                    } = &*status
                        && pending_id == &transfer_id
                    {
                        *status = TransferStatus::Starting {
                            filename: String::from("Preparing transfer..."),
                        };
                    }
                    drop(status);

                    // Set active incoming transfer ID immediately so the
                    // cancel button works even before TransferStarting arrives.
                    set_active_incoming_transfer_id(Some(transfer_id.clone()));

                    if let Err(e) = c.accept_file_transfer(&transfer_id) {
                        error!("Failed to accept file transfer: {}", e);
                        add_notification("Transfer Error", &e.to_string(), "");
                    }
                }
            }
            AppAction::RejectFileTransfer { transfer_id } => {
                if let Some(c) = &client {
                    // Remove from pending requests
                    remove_file_transfer_request(&transfer_id);

                    let mut status = get_transfer_status().lock_or_recover();
                    if let TransferStatus::Pending {
                        transfer_id: pending_id,
                        ..
                    } = &*status
                        && pending_id == &transfer_id
                    {
                        *status = TransferStatus::Idle;
                    }

                    match c.reject_file_transfer(&transfer_id) {
                        Err(e) => {
                            error!("Failed to reject file transfer: {}", e);
                        }
                        _ => {
                            add_notification("Transfer Rejected", "File transfer declined", "");
                        }
                    }
                }
            }
            AppAction::CancelFileTransfer => {
                if let Some(c) = &client {
                    // Cancel ALL live transfers, not just the most recent one:
                    // the single-slot "active id" was overwritten by every new
                    // TransferStarting/TransferProgress, so concurrent
                    // transfers could never be cancelled once a later one
                    // started. The live-transfer registries are the source of
                    // truth.
                    let outgoing_ids: Vec<String> = get_live_outgoing_transfer_ids()
                        .lock_or_recover()
                        .clone()
                        .into_iter()
                        .collect();
                    let incoming_ids: Vec<String> = get_live_incoming_transfer_ids()
                        .lock_or_recover()
                        .clone()
                        .into_iter()
                        .collect();

                    let mut cancelled_any = false;
                    for id in &outgoing_ids {
                        if c.cancel_file_transfer(id).is_ok() {
                            cancelled_any = true;
                        }
                    }
                    for id in &incoming_ids {
                        if c.cancel_incoming_file_transfer(id).is_ok() {
                            cancelled_any = true;
                        }
                    }

                    if cancelled_any {
                        set_active_outgoing_transfer_id(None);
                        set_active_incoming_transfer_id(None);
                        get_live_outgoing_transfer_ids().lock_or_recover().clear();
                        get_live_incoming_transfer_ids().lock_or_recover().clear();
                        for id in outgoing_ids.iter().chain(incoming_ids.iter()) {
                            remove_file_transfer_request(id);
                        }
                        set_transfer_status(TransferStatus::Cancelled {
                            filename: String::from("File transfer"),
                        });
                        add_notification(
                            "Transfer Cancelled",
                            "File transfer(s) have been cancelled",
                            "",
                        );
                    }
                }
            }
            AppAction::ListRemoteFiles { ip, port, path } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let ip_str = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_str.parse() {
                            match c.fs_list_dir(ip_addr, port, path.clone()).await {
                                Ok(entries) => {
                                    *get_current_remote_files().lock_or_recover() = Some(entries);
                                    *get_current_remote_path().lock_or_recover() = path;
                                    *get_remote_files_update().lock_or_recover() = Instant::now();
                                }
                                Err(e) => {
                                    error!("Failed to list remote files: {}", e);
                                    add_notification(
                                        "File Browser",
                                        &format!("Failed to list: {}", e),
                                        "",
                                    );
                                    // Trigger UI update to stop loading spinner even on failure.
                                    *get_remote_files_update().lock_or_recover() = Instant::now();
                                }
                            }
                        }
                    });
                }
            }
            AppAction::SearchRemote {
                ip,
                port,
                path,
                query,
                request_id,
                include_hidden,
            } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            // Bounded breadth-first walk from `path` so a broad
                            // query cannot hammer the remote device forever.
                            const MAX_DIRS: usize = 300;
                            const MAX_RESULTS: usize = 500;
                            const MAX_DEPTH: u8 = 5;

                            let q = query.to_lowercase();
                            let mut results: Vec<FsEntry> = Vec::new();
                            let mut queue = std::collections::VecDeque::from([(path, 0u8)]);
                            let mut visited_dirs = 0usize;

                            while let Some((dir, depth)) = queue.pop_front() {
                                // A newer request superseded this one — bail out.
                                if get_remote_search().lock_or_recover().request_id != request_id {
                                    return;
                                }
                                if visited_dirs >= MAX_DIRS || results.len() >= MAX_RESULTS {
                                    break;
                                }
                                visited_dirs += 1;

                                let entries = match tokio::time::timeout(
                                    std::time::Duration::from_secs(5),
                                    c.fs_list_dir(ip_addr, port, dir),
                                )
                                .await
                                {
                                    Ok(Ok(entries)) => entries,
                                    _ => continue,
                                };

                                for entry in entries {
                                    // When hidden files are unchecked, skip them
                                    // entirely: no match and no descent, so hidden
                                    // subtrees are never scanned (no extra
                                    // remote calls, no results).
                                    if !include_hidden && entry.name.starts_with('.') {
                                        continue;
                                    }
                                    let recurse =
                                        matches!(entry.entry_type, FsEntryType::Directory)
                                            && depth < MAX_DEPTH;
                                    let matched = !q.is_empty()
                                        && entry.name.to_lowercase().contains(q.as_str());

                                    if recurse {
                                        // When the entry is both a match and a recursion
                                        // target, only its path needs duplicating.
                                        let path = if matched {
                                            results.push(FsEntry {
                                                path: entry.path.clone(),
                                                ..entry
                                            });
                                            entry.path
                                        } else {
                                            entry.path
                                        };
                                        queue.push_back((path, depth + 1));
                                    } else if matched {
                                        results.push(entry);
                                    }
                                }
                            }

                            // Commit only if still the active request.
                            {
                                let mut state = get_remote_search().lock_or_recover();
                                if state.request_id != request_id {
                                    return;
                                }
                                state.results = Some(results);
                            }
                            *get_remote_search_update().lock_or_recover() = Instant::now();
                        }
                    });
                }
            }
            AppAction::DownloadFile {
                ip,
                port,
                remote_path,
                filename,
            } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let ip_str = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_str.parse() {
                            let download_dir = get_download_directory_setting()
                                .map(PathBuf::from)
                                .unwrap_or_else(|| {
                                    dirs::download_dir().unwrap_or_else(|| PathBuf::from("."))
                                });
                            // Security: `filename` originates from the remote peer's
                            // directory listing. Sanitize before joining so a crafted
                            // name ("../../.bashrc", absolute path) cannot escape the
                            // download directory (path traversal / arbitrary write).
                            let safe_filename =
                                connected_core::file_transfer::sanitize_filename(&filename);
                            let local_path = download_dir.join(&safe_filename);

                            add_notification(
                                "Download",
                                &format!("Downloading {}...", filename),
                                "",
                            );

                            match c
                                .fs_download_file(
                                    ip_addr,
                                    port,
                                    remote_path.clone(),
                                    local_path.clone(),
                                )
                                .await
                            {
                                Ok(_) => {
                                    add_notification(
                                        "Download",
                                        &format!("Downloaded {}", filename),
                                        "",
                                    );
                                }
                                Err(e) => {
                                    error!("Failed to download file: {}", e);
                                    add_notification("Download Failed", &e.to_string(), "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::DownloadEntries { ip, port, entries } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let ip_str = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_str.parse() {
                            let download_dir = get_download_directory_setting()
                                .map(PathBuf::from)
                                .unwrap_or_else(|| {
                                    dirs::download_dir().unwrap_or_else(|| PathBuf::from("."))
                                });

                            let total = entries.len();
                            add_notification(
                                "Download",
                                &format!("Downloading {} items...", total),
                                "",
                            );

                            let mut downloaded = 0usize;
                            let mut failed = 0usize;
                            let mut skipped = 0usize;
                            let mut reserved_paths = HashSet::new();
                            for entry in entries {
                                let FsEntry {
                                    name,
                                    path,
                                    entry_type,
                                    ..
                                } = entry;
                                let result = match entry_type {
                                    FsEntryType::Directory => {
                                        // Downloads the whole folder recursively into download_dir/<name>
                                        c.fs_download_folder_with_progress(
                                            ip_addr,
                                            port,
                                            path,
                                            download_dir.clone(),
                                            |_, _, _| {},
                                        )
                                        .await
                                        .map(|_| ())
                                    }
                                    FsEntryType::File => {
                                        let local_path = unique_download_path(
                                            &download_dir,
                                            &name,
                                            &mut reserved_paths,
                                        );
                                        c.fs_download_file(ip_addr, port, path, local_path)
                                            .await
                                            .map(|_| ())
                                    }
                                    _ => {
                                        debug!(
                                            "Skipping unsupported entry type for {}: {:?}",
                                            name, entry_type
                                        );
                                        skipped += 1;
                                        continue;
                                    }
                                };
                                match result {
                                    Ok(_) => downloaded += 1,
                                    Err(e) => {
                                        error!("Failed to download {}: {}", name, e);
                                        failed += 1;
                                    }
                                }
                            }

                            let (title, message) = match (failed, skipped, downloaded) {
                                // Clean run
                                (0, 0, _) => (
                                    "Download Succeeded",
                                    format!("Downloaded {downloaded} items"),
                                ),
                                // Everything came through, but some entries were not downloadable types
                                (0, _, _) => (
                                    "Download Succeeded",
                                    format!("Downloaded {downloaded} items, {skipped} skipped"),
                                ),
                                // Nothing succeeded and nothing was skipped
                                (_, 0, 0) => {
                                    ("Download Failed", format!("All {failed} items failed"))
                                }
                                // Mixed outcome
                                _ => {
                                    let mut msg =
                                        format!("{downloaded} downloaded, {failed} failed");
                                    if skipped > 0 {
                                        msg.push_str(&format!(", {skipped} skipped"));
                                    }
                                    ("Download Partially Failed", msg)
                                }
                            };
                            add_notification(title, &message, "");
                        }
                    });
                }
            }
            AppAction::PreviewFile {
                ip,
                port,
                remote_path,
                filename,
            } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let ip_str = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_str.parse() {
                            let temp_dir = std::env::temp_dir();
                            let local_path = temp_dir
                                .join(format!("connected-preview-{}.tmp", uuid::Uuid::new_v4()));

                            add_notification("Preview", &format!("Loading {}...", filename), "");

                            match c
                                .fs_download_file(
                                    ip_addr,
                                    port,
                                    remote_path.clone(),
                                    local_path.clone(),
                                )
                                .await
                            {
                                Ok(bytes) => {
                                    // Cap previews to bound memory and DOM/base64 size;
                                    // larger files should be transferred, not previewed.
                                    const MAX_PREVIEW_BYTES: u64 = 32 * 1024 * 1024;
                                    if bytes > MAX_PREVIEW_BYTES {
                                        let _ = tokio::fs::remove_file(&local_path).await;
                                        add_notification(
                                            "Preview Too Large",
                                            &format!(
                                                "{} is {} MB — preview is limited to {} MB",
                                                filename,
                                                bytes / (1024 * 1024),
                                                MAX_PREVIEW_BYTES / (1024 * 1024)
                                            ),
                                            "",
                                        );
                                        return;
                                    }
                                    // Read BEFORE deleting the temp file.
                                    let read_res = tokio::fs::read(&local_path).await;
                                    let _ = tokio::fs::remove_file(&local_path).await;

                                    if let Ok(data) = read_res {
                                        let mime = mime_guess::from_path(&filename)
                                            .first_or_octet_stream()
                                            .to_string();

                                        *get_preview_data().lock_or_recover() = Some(PreviewData {
                                            filename,
                                            remote_path,
                                            mime_type: mime,
                                            data: std::sync::Arc::new(data),
                                        });
                                        *crate::state::get_preview_update().lock_or_recover() =
                                            std::time::Instant::now();
                                    } else {
                                        add_notification("Preview", "Failed to read file", "");
                                    }
                                }
                                Err(e) => {
                                    let _ = tokio::fs::remove_file(&local_path).await;
                                    error!("Failed to preview file: {}", e);
                                    add_notification("Preview Failed", &e.to_string(), "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::OpenRemoteFile {
                ip,
                port,
                remote_path,
                filename,
            } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        let Ok(ip_addr) = ip.parse::<std::net::IpAddr>() else {
                            return;
                        };

                        // Video/audio: expose a localhost range proxy so the
                        // external player can start immediately and seek while
                        // the file is still being fetched.
                        let mime = mime_guess::from_path(&filename).first_or_octet_stream();
                        let streamable = matches!(mime.type_().as_str(), "video" | "audio");
                        if streamable
                            && let Ok(metadata) =
                                c.fs_get_metadata(ip_addr, port, remote_path.clone()).await
                            && metadata.size > 0
                            && let Some(url) = crate::stream_server::publish(
                                c.clone(),
                                ip_addr,
                                port,
                                remote_path.clone(),
                                filename.clone(),
                                metadata.size,
                            )
                        {
                            add_notification("Opening", &format!("Streaming {}...", filename), "");
                            if let Err(error) =
                                crate::utils::open_url_with_default_app(&url, mime.essence_str())
                            {
                                add_notification("Open Failed", &error, "");
                            }
                            return;
                        }

                        download_and_open(c, ip_addr, port, remote_path, filename).await;
                    });
                }
            }
            AppAction::GetThumbnail { ip, port, path } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    let ip_str = ip.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip_str.parse() {
                            // Don't fetch if we already have it (though controller logic usually implies intent to fetch)
                            // But strictly speaking, the UI might check before sending action.
                            // Here we just fetch.
                            match c.fs_get_thumbnail(ip_addr, port, path.clone()).await {
                                Ok(data) => {
                                    if !data.is_empty() {
                                        use crate::state::{get_thumbnails, get_thumbnails_update};
                                        get_thumbnails().lock_or_recover().insert(path, data);
                                        *get_thumbnails_update().lock_or_recover() =
                                            std::time::Instant::now();
                                    }
                                }
                                Err(e) => {
                                    warn!("Failed to get thumbnail for {}: {}", path, e);
                                }
                            }
                        }
                    });
                }
            }
            AppAction::ClosePreview => {
                *get_preview_data().lock_or_recover() = None;
                *crate::state::get_preview_update().lock_or_recover() = std::time::Instant::now();
            }
            AppAction::ToggleMediaControl { enabled, notify } => {
                *get_media_enabled().lock_or_recover() = enabled;
                if enabled {
                    // Abort any previous poller before spawning a new one: a quick
                    // off→on toggle otherwise leaves two live pollers broadcasting
                    // duplicate state to peers (the old one only notices the flag
                    // on its next tick, which adaptive backoff can stretch to ~5s).
                    if let Some(old) = MEDIA_POLLER_HANDLE.lock_or_recover().take() {
                        old.abort();
                    }
                    info!("Media Poller Started");
                    if let Some(c) = &client {
                        let c = c.clone();
                        // Start MPRIS poller with longer interval to reduce CPU usage
                        let handle = tokio::spawn(async move {
                            // Use 2 second interval instead of 1 second to reduce CPU wakeups
                            let mut interval =
                                tokio::time::interval(std::time::Duration::from_secs(2));
                            let mut last_title = String::new();
                            let mut last_playing = false;
                            let mut consecutive_no_change = 0u32;
                            const MAX_CONSECUTIVE_NO_CHANGE: u32 = 15; // Cap to prevent infinite growth

                            // We need to check the atomic flag in the loop
                            while *get_media_enabled().lock_or_recover() {
                                interval.tick().await;

                                // Adaptive polling: if nothing changes for a while, slow down
                                // Cap the counter to prevent repeated long sleeps from accumulating
                                if consecutive_no_change > 10
                                    && consecutive_no_change <= MAX_CONSECUTIVE_NO_CHANGE
                                {
                                    // After 20 seconds of no change, add extra delay (poll every ~5 seconds)
                                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                                }

                                #[cfg(target_os = "windows")]
                                let runtime_handle = tokio::runtime::Handle::current();

                                let state_update: Option<MediaPollStateUpdate> =
                                    tokio::task::spawn_blocking(
                                        move || -> Option<MediaPollStateUpdate> {
                                            #[cfg(target_os = "linux")]
                                            {
                                                // Manual D-Bus scan to bypass broken playerctld
                                                use dbus::ffidisp::{BusType, Connection};
                                                use mpris::Player;

                                                // Use cached MPRIS names to avoid repeated DBus queries
                                                let mpris_names = match get_cached_mpris_names() {
                                                    Some(names) => names,
                                                    None => return None,
                                                };

                                                // Find first playing, or just first one
                                                let mut best_candidate: Option<MediaPollStateUpdate> = None;

                                                for name in &mpris_names {
                                                    // Player::new takes (conn, bus_name, timeout_ms)
                                                    // We must create a new connection for each player because Player::new takes ownership
                                                    if let Ok(p_conn) =
                                                        Connection::get_private(BusType::Session)
                                                        && let Ok(player) =
                                                            Player::new(p_conn, name.clone(), 1500)
                                                    {
                                                        let _identity = player.identity().to_string();
                                                        let meta = player.get_metadata().ok();
                                                        let status = player.get_playback_status().ok();
                                                        let playing = matches!(
                                                            status,
                                                            Some(PlaybackStatus::Playing)
                                                        );

                                                        let title = meta.as_ref().and_then(|m| {
                                                            m.title().map(|s| s.to_string())
                                                        });
                                                        let artist = meta.as_ref().and_then(|m| {
                                                            m.artists().map(|a| a.join(", "))
                                                        });
                                                        let album = meta.as_ref().and_then(|m| {
                                                            m.album_name().map(|s| s.to_string())
                                                        });

                                                        let candidate: MediaPollStateUpdate =
                                                            (title, artist, album, playing);

                                                        if playing {
                                                            // Found a playing one, return immediately
                                                            return Some(candidate);
                                                        } else if best_candidate.is_none() {
                                                            // Keep as fallback
                                                            best_candidate = Some(candidate);
                                                        }
                                                    }
                                                }

                                                best_candidate
                                            }

                                            #[cfg(target_os = "windows")]
                                            {
                                                use windows::Media::Control::{GlobalSystemMediaTransportControlsSessionManager, GlobalSystemMediaTransportControlsSessionPlaybackStatus};

                                                async fn get_media_state_windows() -> windows::core::Result<Option<MediaPollStateUpdate>> {
                                                    let manager: GlobalSystemMediaTransportControlsSessionManager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()?.await?;
                                                    let session = manager.GetCurrentSession()?;

                                                    let properties: windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties = session.TryGetMediaPropertiesAsync()?.await?;

                                                    let title = properties.Title()?;
                                                    let artist = properties.Artist()?;
                                                    let album = properties.AlbumTitle()?;

                                                    // Timeline is not strictly needed for basic title/artist
                                                    // let timeline = session.GetTimelineProperties()?;
                                                    let status = session.GetPlaybackInfo()?.PlaybackStatus()?;

                                                    let playing = status == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing;

                                                    let title_str = if !title.is_empty() { Some(title.to_string_lossy()) } else { None };
                                                    let artist_str = if !artist.is_empty() { Some(artist.to_string_lossy()) } else { None };
                                                    let album_str = if !album.is_empty() { Some(album.to_string_lossy()) } else { None };

                                                    Ok(Some((title_str, artist_str, album_str, playing)))
                                                }

                                                runtime_handle
                                                    .block_on(get_media_state_windows())
                                                    .unwrap_or_default()
                                            }

                                            #[cfg(target_os = "macos")]
                                            {
                                                crate::macos_media::current_media_state().map(
                                                    |state| {
                                                        (
                                                            state.title,
                                                            state.artist,
                                                            state.album,
                                                            state.playing,
                                                        )
                                                    },
                                                )
                                            }

                                            #[cfg(not(any(
                                                target_os = "linux",
                                                target_os = "macos",
                                                target_os = "windows"
                                            )))]
                                            {
                                                None
                                            }
                                        },
                                    )
                                .await
                                .unwrap_or(None);

                                if let Some((title, artist, album, playing)) = state_update {
                                    let current_title: String = title.clone().unwrap_or_default();

                                    // Only send update if changed
                                    if current_title != last_title || playing != last_playing {
                                        last_title = current_title;
                                        last_playing = playing;
                                        consecutive_no_change = 0; // Reset adaptive polling counter on change

                                        let state = MediaState {
                                            title,
                                            artist,
                                            album,
                                            playing,
                                        };

                                        // Update local state too
                                        *get_current_media().lock_or_recover() =
                                            Some(RemoteMedia {
                                                state: state.clone(),
                                                source_device_id: "local".to_string(),
                                            });

                                        // Broadcast to all trusted peers
                                        let peers = c.get_trusted_peers();
                                        for peer in peers {
                                            if let Some(device_id) = peer.device_id {
                                                // Find IP
                                                let discovered = c.get_discovered_devices();
                                                if let Some(d) =
                                                    discovered.iter().find(|d| d.id == device_id)
                                                    && let Some(ip) = d.ip_addr()
                                                {
                                                    let _ = c
                                                        .send_media_control(
                                                            ip,
                                                            d.port,
                                                            MediaControlMessage::StateUpdate(
                                                                state.clone(),
                                                            ),
                                                        )
                                                        .await;
                                                }
                                            }
                                        }
                                    }
                                } else {
                                    // Cap to prevent unbounded growth
                                    if consecutive_no_change < MAX_CONSECUTIVE_NO_CHANGE {
                                        consecutive_no_change += 1;
                                    }
                                }
                            }
                            info!("Media poller stopped");
                        });
                        *MEDIA_POLLER_HANDLE.lock_or_recover() = Some(handle);
                        if notify {
                            add_notification("Media Control", "Media control enabled", "");
                        }
                    }
                } else {
                    // Also stop any live poller promptly on explicit disable.
                    if let Some(old) = MEDIA_POLLER_HANDLE.lock_or_recover().take() {
                        old.abort();
                    }
                    if notify {
                        add_notification("Media Control", "Media control disabled", "");
                    }
                }
            }
            AppAction::SendMediaCommand { ip, port, command } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let _ = c
                                .send_media_control(
                                    ip_addr,
                                    port,
                                    MediaControlMessage::Command(command),
                                )
                                .await;
                        }
                    });
                }
            }
            AppAction::ControlRemoteMedia(command) => {
                if let Some(c) = &client {
                    let device = {
                        let device_id = get_last_remote_media_device_id()
                            .lock_or_recover()
                            .clone()
                            .unwrap_or_default();
                        if device_id.is_empty() || device_id == "local" || device_id == "unknown" {
                            None
                        } else {
                            let store = get_devices_store().lock_or_recover();
                            store.get(&device_id).cloned()
                        }
                    };

                    if let Some(device) = device {
                        if device.ip == "0.0.0.0" {
                            warn!("Remote media control unavailable in offline mode");
                            continue;
                        }
                        let c = c.clone();
                        tokio::spawn(async move {
                            if let Ok(ip_addr) = device.ip.parse() {
                                let _ = c
                                    .send_media_control(
                                        ip_addr,
                                        device.port,
                                        MediaControlMessage::Command(command),
                                    )
                                    .await;
                            }
                        });
                    }
                }
            }
            AppAction::SendRemoteCommand { ip, port, command } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let _ = c
                                .send_remote_command(
                                    ip_addr,
                                    port,
                                    connected_core::RemoteCommandMessage::Command(command),
                                )
                                .await;
                        }
                    });
                }
            }
            AppAction::RequestContactsSync { ip, port } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::ContactsSyncRequest;
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("Contacts sync request sent to {}:{}", ip, port);
                                }
                                Err(e) => {
                                    error!(
                                        "Failed to request contacts sync to {}:{}: {}",
                                        ip, port, e
                                    );
                                    let user_msg = if e.to_string().contains("timed out") {
                                        "Connection timed out. Is the device online?".to_string()
                                    } else {
                                        format!("Sync failed: {}", e)
                                    };
                                    add_notification("Phone", &user_msg, "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::RequestConversationsSync { ip, port } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::ConversationsSyncRequest;
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("Conversations sync request sent to {}:{}", ip, port);
                                }
                                Err(e) => {
                                    error!(
                                        "Failed to request conversations sync to {}:{}: {}",
                                        ip, port, e
                                    );
                                    let user_msg = if e.to_string().contains("timed out") {
                                        "Connection timed out. Is the device online?".to_string()
                                    } else {
                                        format!("Sync failed: {}", e)
                                    };
                                    add_notification("Phone", &user_msg, "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::RequestCallLog { ip, port, limit } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::CallLogRequest {
                                limit,
                                before_timestamp: None,
                            };
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("Call log request sent to {}:{}", ip, port);
                                }
                                Err(e) => {
                                    error!("Failed to request call log to {}:{}: {}", ip, port, e);
                                    let user_msg = if e.to_string().contains("timed out") {
                                        "Connection timed out. Is the device online?".to_string()
                                    } else {
                                        format!("Sync failed: {}", e)
                                    };
                                    add_notification("Phone", &user_msg, "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::RequestMessages {
                ip,
                port,
                thread_id,
                limit,
            } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::MessagesRequest {
                                thread_id,
                                limit,
                                before_timestamp: None,
                            };
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("Messages request sent to {}:{}", ip, port);
                                }
                                Err(e) => {
                                    error!("Failed to request messages: {}", e);
                                    add_notification("Phone", &format!("Failed: {}", e), "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::SendSms { ip, port, to, body } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::SendSms {
                                to: to.clone(),
                                body: body.clone(),
                            };
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("SMS send request sent to {}:{}", ip, port);
                                    add_notification(
                                        "Phone",
                                        &format!("Sending SMS to {}...", to),
                                        "",
                                    );
                                }
                                Err(e) => {
                                    error!("Failed to send SMS: {}", e);
                                    add_notification("Phone", &format!("Failed: {}", e), "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::InitiateCall { ip, port, number } => {
                if let Some(c) = &client {
                    let c = c.clone();
                    tokio::spawn(async move {
                        if let Ok(ip_addr) = ip.parse() {
                            let msg = TelephonyMessage::InitiateCall {
                                number: number.clone(),
                            };
                            match c.send_telephony(ip_addr, port, msg).await {
                                Ok(_) => {
                                    info!("Dialer request sent to {}:{}", ip, port);
                                    add_notification(
                                        "Phone",
                                        &format!(
                                            "Dialer request sent for {} — confirm the call on your phone.",
                                            number
                                        ),
                                        "",
                                    );
                                }
                                Err(e) => {
                                    error!("Failed to initiate call: {}", e);
                                    add_notification("Phone", &format!("Failed: {}", e), "");
                                }
                            }
                        }
                    });
                }
            }
            AppAction::RefreshDiscovery => {
                info!(
                    "Refreshed discovery due to adapter state change - performing lightweight refresh"
                );
                if let Some(c) = &client {
                    c.refresh_discovery();

                    let saved = get_saved_devices_setting();
                    for (device_id, info) in saved {
                        if info.ip == "0.0.0.0" {
                            continue;
                        }
                        let device_type = info.device_type;
                        if let Ok(ip) = info.ip.parse() {
                            let _ = c.inject_proximity_device(
                                device_id,
                                info.name,
                                device_type,
                                ip,
                                info.port,
                            );
                        }
                    }
                }
            }
            AppAction::RefreshDevices => {
                if let Some(c) = &client {
                    info!("Lightweight discovery refresh requested by user");
                    // Preserve trusted devices across the refresh: clearing the whole
                    // store previously made offline-but-trusted peers vanish until
                    // restart, removing the ability to see/manage them.
                    let trusted_snapshot: Vec<DeviceInfo> = get_devices_store()
                        .lock_or_recover()
                        .values()
                        .filter(|d| d.is_trusted)
                        .cloned()
                        .collect();
                    get_devices_store().lock_or_recover().clear();
                    {
                        let mut store = get_devices_store().lock_or_recover();
                        for t in trusted_snapshot {
                            store.insert(t.id.clone(), t);
                        }
                    }
                    c.refresh_discovery();
                    // Re-fetch after a short delay to let mDNS browse loop pick up responses
                    let c_refresh = c.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                        let discovered = c_refresh.get_discovered_devices();
                        let mut store = get_devices_store().lock_or_recover();
                        for d in discovered {
                            let mut info: DeviceInfo = d.clone().into();
                            info.is_trusted = c_refresh.is_device_trusted(&d.id);
                            store.insert(info.id.clone(), info);
                        }
                    });
                }
            }
            AppAction::SetDownloadDirectory { path } => {
                set_download_directory_setting(Some(path.clone()));
                if let Some(c) = &client {
                    if let Err(e) = c.set_download_dir(PathBuf::from(&path)) {
                        error!("Failed to set download directory: {}", e);
                        add_notification(
                            "Error",
                            &format!("Failed to set download directory: {}", e),
                            "",
                        );
                    } else {
                        info!("Download directory set to: {}", path);
                        add_notification(
                            "Settings",
                            &format!("Download directory set to {}", path),
                            "",
                        );
                    }
                }
            }
            AppAction::SetSharedFolder { path } => {
                set_shared_folder_setting(Some(path.clone()));
                if let Some(c) = &client {
                    c.register_filesystem_provider(Box::new(DesktopFilesystemProvider::with_root(
                        PathBuf::from(&path),
                    )));
                    info!("Shared folder set to: {}", path);
                    add_notification("Settings", &format!("Shared folder set to {}", path), "");
                }
            }
            AppAction::SetAutostart(enabled) => {
                match crate::autostart::set_enabled(enabled).await {
                    Ok(()) => {
                        let actual_state = crate::autostart::is_enabled();
                        set_autostart_enabled_setting(actual_state);

                        if actual_state == enabled {
                            info!("Autostart set to {}", enabled);
                            add_notification(
                                "Settings",
                                if enabled {
                                    "Connected will start automatically when you log in"
                                } else {
                                    "Connected will no longer start automatically"
                                },
                                "",
                            );
                        } else {
                            warn!(
                                "Autostart request did not match final state (requested {}, actual {})",
                                enabled, actual_state
                            );
                            add_notification(
                                "Settings",
                                "Autostart state could not be verified. Check your system startup settings.",
                                "",
                            );
                        }
                    }
                    Err(e) => {
                        error!("Failed to update autostart setting: {}", e);
                        set_autostart_enabled_setting(crate::autostart::is_enabled());
                        add_notification(
                            "Settings",
                            &format!("Failed to update startup setting: {e}"),
                            "",
                        );
                    }
                }
            }
            AppAction::CheckForUpdates => {
                #[cfg(target_os = "windows")]
                {
                    add_notification(
                        "Updates",
                        "Windows updates are managed by Microsoft Store.",
                        "",
                    );
                }

                #[cfg(not(target_os = "windows"))]
                {
                    if let Some(store) = crate::utils::updates_managed_by() {
                        add_notification(
                            "Updates",
                            &format!(
                                "Updates are managed by {store}. Use your software center to update Connected."
                            ),
                            "",
                        );
                    } else {
                        tokio::spawn(async move {
                            let platform = if cfg!(target_os = "linux") {
                                "linux"
                            } else if cfg!(target_os = "macos") {
                                "macos"
                            } else if cfg!(target_os = "windows") {
                                "windows"
                            } else {
                                "unknown"
                            };

                            let current_version = env!("CARGO_PKG_VERSION").to_string();

                            match UpdateChecker::check_for_updates(
                                current_version,
                                platform.to_string(),
                            )
                            .await
                            {
                                Ok(info) => {
                                    *crate::state::get_update_info().lock_or_recover() =
                                        Some(info.clone());
                                    if info.has_update {
                                        add_notification(
                                            "Update Available",
                                            &format!(
                                                "Version {} is available",
                                                info.latest_version
                                            ),
                                            "",
                                        );
                                    } else {
                                        add_notification("Updates", "You are up to date", "");
                                    }
                                }
                                Err(e) => {
                                    error!("Update check failed: {}", e);
                                    add_notification("Update Check Failed", &e.to_string(), "");
                                }
                            }
                        });
                    }
                }
            }
            AppAction::PerformUpdate => {
                #[cfg(target_os = "windows")]
                {
                    add_notification(
                        "Updates",
                        "Windows updates are managed by Microsoft Store.",
                        "",
                    );
                }

                #[cfg(not(target_os = "windows"))]
                {
                    if let Some(store) = crate::utils::updates_managed_by() {
                        add_notification(
                            "Updates",
                            &format!(
                                "Updates are managed by {store}. Use your software center to update Connected."
                            ),
                            "",
                        );
                    } else {
                        let info_opt = crate::state::get_update_info().lock_or_recover().clone();
                        if let Some(info) = info_opt {
                            if let Some(url) = info.download_url {
                                #[cfg(target_os = "macos")]
                                {
                                    add_notification("Updates", "Downloading update…", "");
                                    let url_clone = url.clone();
                                    tokio::spawn(async move {
                                        match install_macos_update(&url_clone).await {
                                            Ok(()) => {
                                                info!("macOS update installed, restarting…");
                                            }
                                            Err(e) => {
                                                error!("macOS update failed: {}", e);
                                                add_notification(
                                                    "Update Failed",
                                                    &e.to_string(),
                                                    "",
                                                );
                                            }
                                        }
                                    });
                                }

                                #[cfg(target_os = "linux")]
                                {
                                    if is_running_as_appimage() || is_installed_via_flatpak() {
                                        let label = if is_running_as_appimage() {
                                            "AppImage"
                                        } else {
                                            "Flatpak"
                                        };
                                        add_notification("Updates", "Downloading update…", "");
                                        let url_clone = url.clone();
                                        tokio::spawn(async move {
                                            let result = if is_running_as_appimage() {
                                                install_linux_appimage_update(&url_clone).await
                                            } else {
                                                install_linux_flatpak_update(&url_clone).await
                                            };
                                            match result {
                                                Ok(()) => {
                                                    info!(
                                                        "{} update installed, restarting…",
                                                        label
                                                    );
                                                }
                                                Err(e) => {
                                                    error!("{} update failed: {}", label, e);
                                                    add_notification(
                                                        "Update Failed",
                                                        &e.to_string(),
                                                        "",
                                                    );
                                                }
                                            }
                                        });
                                    } else {
                                        info!("Opening update URL: {}", url);
                                        if let Err(e) =
                                            std::process::Command::new("xdg-open").arg(&url).spawn()
                                        {
                                            error!("Failed to open update URL: {}", e);
                                            add_notification(
                                                "Update",
                                                "Failed to open update URL",
                                                "",
                                            );
                                        }
                                    }
                                }

                                #[cfg(not(any(
                                    target_os = "linux",
                                    target_os = "macos",
                                    target_os = "windows"
                                )))]
                                {
                                    info!("Opening update URL: {}", url);
                                }
                            } else {
                                add_notification("Update", "No download URL found", "");
                            }
                        }
                    }
                }
            }
            #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
            AppAction::PickAndSendFiles => {
                if let Some(device) = crate::state::get_default_device() {
                    if device.ip == "0.0.0.0" || device.ip.is_empty() {
                        add_notification(
                            "Offline Mode",
                            "Offline transfer not supported. Connect to same network.",
                            "",
                        );
                    } else {
                        info!(
                            "PickAndSendFiles: sending to {} ({}:{})",
                            device.name, device.ip, device.port
                        );
                        let c = client.clone();
                        tokio::spawn(async move {
                            let picked = rfd::AsyncFileDialog::new()
                                .set_title("Select files to send")
                                .pick_files()
                                .await;
                            info!(
                                "PickAndSendFiles: dialog closed, {} file(s) selected",
                                picked.as_ref().map(|v| v.len()).unwrap_or(0)
                            );
                            if let Some(handles) = picked {
                                let paths: Vec<String> = handles
                                    .into_iter()
                                    .map(|h| h.path().display().to_string())
                                    .collect();

                                if !paths.is_empty()
                                    && let (Some(c), Ok(ip)) = (c, device.ip.parse())
                                {
                                    for path in paths {
                                        let _ =
                                            c.send_file(ip, device.port, PathBuf::from(path)).await;
                                    }
                                }
                            }
                        });
                    }
                } else {
                    add_notification(
                        "Send Files",
                        "No device available. Pair a device first.",
                        "",
                    );
                }
            }
            AppAction::Shutdown => {
                info!("Shutdown requested — cancelling active transfers");
                if let Some(c) = &client {
                    c.cancel_all_file_transfers();
                }
                flush_settings();
                set_active_outgoing_transfer_id(None);
                set_active_incoming_transfer_id(None);
                set_transfer_status(TransferStatus::Idle);
                // Ack so `quit_application` can exit deterministically instead
                // of hoping a fixed 500ms sleep was enough.
                crate::state::mark_shutdown_complete();
                break;
            }
        }
    }

    if let Some(handle) = clipboard_monitor {
        handle.abort();
    }
}

async fn download_and_open(
    c: Arc<ConnectedClient>,
    ip_addr: std::net::IpAddr,
    port: u16,
    remote_path: String,
    filename: String,
) {
    let dir = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("connected")
        .join("opened");
    if tokio::fs::create_dir_all(&dir).await.is_err() {
        add_notification("Open Failed", "Could not create the cache folder", "");
        return;
    }
    let safe_name = std::path::Path::new(&filename)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "file".to_string());
    let local_path = dir.join(format!("{}-{}", uuid::Uuid::new_v4(), safe_name));

    add_notification("Opening", &format!("Downloading {}...", filename), "");
    match c
        .fs_download_file(ip_addr, port, remote_path, local_path.clone())
        .await
    {
        Ok(_) => {
            if let Err(error) = crate::utils::open_path_with_default_app(&local_path) {
                add_notification("Open Failed", &error, "");
            }
        }
        Err(error) => {
            let _ = tokio::fs::remove_file(&local_path).await;
            add_notification("Open Failed", &error.to_string(), "");
        }
    }
}
