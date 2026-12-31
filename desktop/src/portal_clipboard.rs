//! Clipboard access through the Clipboard portal for Flatpak Wayland sessions.
//!
//! GNOME/Mutter does not implement the Wayland data-control protocols, and
//! `--socket=fallback-x11` hides X11 on Wayland. This fallback opens one
//! persistent RemoteDesktop session with clipboard access and serves reads and
//! writes over the Clipboard portal.

use std::io::{Read, Write};
use std::sync::OnceLock;
use std::sync::mpsc::{SyncSender, sync_channel};

use ashpd::desktop::clipboard::{
    Clipboard, RequestClipboardOptions, SelectionOwnerChanged, SetSelectionOptions,
};
use ashpd::desktop::remote_desktop::{
    DeviceType, RemoteDesktop, SelectDevicesOptions, StartOptions,
};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tracing::{debug, warn};

const MIME_TEXT: &str = "text/plain;charset=utf-8";
const TOKEN_FILE: &str = "portal-clipboard-token";

enum Command {
    Get(SyncSender<String>),
    Set(String),
}

static SENDER: OnceLock<UnboundedSender<Command>> = OnceLock::new();

fn sender() -> Option<&'static UnboundedSender<Command>> {
    let sender = SENDER.get_or_init(|| {
        let (tx, rx) = unbounded_channel();
        let spawned = std::thread::Builder::new()
            .name("connected-portal-clipboard".to_string())
            .spawn(move || run_worker(rx));
        if let Err(error) = spawned {
            warn!("Failed to start portal clipboard worker: {error}");
        }
        tx
    });
    (!sender.is_closed()).then_some(sender)
}

pub fn get_text() -> String {
    let Some(sender) = sender() else {
        return String::new();
    };
    let (reply_tx, reply_rx) = sync_channel(1);
    if sender.send(Command::Get(reply_tx)).is_err() {
        return String::new();
    }
    reply_rx.try_recv().unwrap_or_default()
}

pub fn set_text(text: &str) {
    if let Some(sender) = sender() {
        let _ = sender.send(Command::Set(text.to_string()));
    }
}

fn run_worker(rx: UnboundedReceiver<Command>) {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            warn!("Failed to start portal clipboard runtime: {error}");
            return;
        }
    };
    runtime.block_on(worker(rx));
}

async fn worker(mut rx: UnboundedReceiver<Command>) {
    let saved_token = load_token();
    let established = match saved_token.as_deref() {
        Some(token) => match establish_session(Some(token)).await {
            Ok(session) => Ok(session),
            Err(error) => {
                debug!("Portal clipboard restore token failed: {error}");
                clear_token();
                establish_session(None).await
            }
        },
        None => establish_session(None).await,
    };

    let (portal, clipboard, session, response) = match established {
        Ok(established) => established,
        Err(error) => {
            warn!("Portal clipboard unavailable: {error}");
            return;
        }
    };

    if let Some(token) = response.restore_token() {
        save_token(token);
    }

    let mut owner_changed = clipboard
        .receive_selection_owner_changed::<RemoteDesktop>()
        .await
        .ok()
        .map(Box::pin);
    let mut transfers = clipboard
        .receive_selection_transfer::<RemoteDesktop>()
        .await
        .ok()
        .map(Box::pin);

    let mut local_text: Option<String> = None;

    loop {
        tokio::select! {
            command = rx.recv() => {
                let Some(command) = command else {
                    break;
                };
                match command {
                    Command::Get(reply) => {
                        let text = match &local_text {
                            Some(text) => text.clone(),
                            None => read_selection(&clipboard, &session).await.unwrap_or_default(),
                        };
                        let _ = reply.send(text);
                    }
                    Command::Set(text) => {
                        match clipboard
                            .set_selection(
                                &session,
                                SetSelectionOptions::default().set_mime_types(&[MIME_TEXT]),
                            )
                            .await
                        {
                            Ok(()) => local_text = Some(text),
                            Err(error) => warn!("Portal clipboard set failed: {error}"),
                        }
                    }
                }
            }
            item = next_owner_change(&mut owner_changed) => {
                if let Some((_session, changed)) = item
                    && changed.session_is_owner() == Some(false)
                {
                    local_text = None;
                }
            }
            item = next_transfer(&mut transfers) => {
                if let Some((_session, mime_type, serial)) = item {
                    let ok = if mime_type == MIME_TEXT {
                        serve_selection(&clipboard, &session, serial, local_text.as_deref()).await
                    } else {
                        false
                    };
                    let _ = clipboard.selection_write_done(&session, serial, ok).await;
                }
            }
        }
    }

    let _ = session.close().await;
    let _ = portal;
    let _ = clipboard;
}

async fn establish_session(
    restore_token: Option<&str>,
) -> Result<
    (
        RemoteDesktop,
        Clipboard,
        Session<RemoteDesktop>,
        ashpd::desktop::remote_desktop::SelectedDevices,
    ),
    String,
> {
    let portal = RemoteDesktop::new()
        .await
        .map_err(|error| error.to_string())?;
    let clipboard = Clipboard::new().await.map_err(|error| error.to_string())?;
    let session = portal
        .create_session(Default::default())
        .await
        .map_err(|error| error.to_string())?;

    let device_result = portal
        .select_devices(
            &session,
            SelectDevicesOptions::default()
                .set_devices(DeviceType::empty())
                .set_persist_mode(PersistMode::ExplicitlyRevoked)
                .set_restore_token(restore_token),
        )
        .await;
    if let Err(error) = device_result {
        let _ = session.close().await;
        return Err(format!("select devices: {error}"));
    }

    if let Err(error) = clipboard
        .request(&session, RequestClipboardOptions::default())
        .await
    {
        let _ = session.close().await;
        return Err(format!("request clipboard: {error}"));
    }

    let response = match portal.start(&session, None, StartOptions::default()).await {
        Ok(request) => match request.response() {
            Ok(response) => response,
            Err(error) => {
                let _ = session.close().await;
                return Err(format!("start: {error}"));
            }
        },
        Err(error) => {
            let _ = session.close().await;
            return Err(format!("start: {error}"));
        }
    };

    if !response.is_clipboard_enabled() {
        let _ = session.close().await;
        return Err("clipboard access was not granted".to_string());
    }

    Ok((portal, clipboard, session, response))
}

async fn read_selection(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
) -> Result<String, String> {
    let fd = clipboard
        .selection_read(session, MIME_TEXT)
        .await
        .map_err(|error| error.to_string())?;
    let mut file = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|error| error.to_string())?;
    Ok(text)
}

async fn serve_selection(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    serial: u32,
    text: Option<&str>,
) -> bool {
    let Some(text) = text else {
        return false;
    };
    let Ok(fd) = clipboard.selection_write(session, serial).await else {
        return false;
    };
    let mut file = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
    let ok = file
        .write_all(text.as_bytes())
        .and_then(|()| file.flush())
        .is_ok();
    drop(file);
    ok
}

async fn next_owner_change<S>(
    stream: &mut Option<std::pin::Pin<Box<S>>>,
) -> Option<(Session<RemoteDesktop>, SelectionOwnerChanged)>
where
    S: futures_util::Stream<Item = (Session<RemoteDesktop>, SelectionOwnerChanged)>,
{
    match stream.as_mut() {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

async fn next_transfer<S>(
    stream: &mut Option<std::pin::Pin<Box<S>>>,
) -> Option<(Session<RemoteDesktop>, String, u32)>
where
    S: futures_util::Stream<Item = (Session<RemoteDesktop>, String, u32)>,
{
    match stream.as_mut() {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
    }
}

fn token_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("connected").join(TOKEN_FILE))
}

fn load_token() -> Option<String> {
    let path = token_path()?;
    std::fs::read_to_string(path)
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
}

fn save_token(token: &str) {
    let Some(path) = token_path() else {
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(error) = std::fs::create_dir_all(parent)
    {
        warn!("Failed to create portal clipboard token directory: {error}");
        return;
    }
    if let Err(error) = std::fs::write(&path, token) {
        warn!("Failed to save portal clipboard token: {error}");
    }
}

fn clear_token() {
    if let Some(path) = token_path() {
        let _ = std::fs::remove_file(path);
    }
}
