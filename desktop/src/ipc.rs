//! Single-instance wakeup IPC.
//!
//! A second launch writes a wakeup marker and (on Unix) connects to the
//! first instance's socket. The UI polls [`take_wakeup_request`] on its
//! tick and activates the window itself, so this module stays window-agnostic.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static WAKEUP_REQUESTED: AtomicBool = AtomicBool::new(false);
static HIDE_REQUESTED: AtomicBool = AtomicBool::new(false);
static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);
static WINDOW_ALIVE: AtomicBool = AtomicBool::new(false);
static WAKEUP_LISTENER_STARTED: AtomicBool = AtomicBool::new(false);
static LAST_WAKEUP_MARKER: AtomicU64 = AtomicU64::new(0);

fn connected_data_dir() -> PathBuf {
    let data_dir = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
    data_dir.join("connected-desktop")
}

fn wakeup_marker_path() -> PathBuf {
    connected_data_dir().join("wakeup.signal")
}

fn current_wakeup_marker_value() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
        .min(u64::MAX as u128) as u64
}

fn write_wakeup_marker() -> u64 {
    let connected_dir = connected_data_dir();
    let _ = std::fs::create_dir_all(&connected_dir);
    let marker = current_wakeup_marker_value();
    let _ = std::fs::write(wakeup_marker_path(), marker.to_string());
    marker
}

fn read_wakeup_marker() -> Option<u64> {
    let raw = std::fs::read_to_string(wakeup_marker_path()).ok()?;
    raw.trim().parse::<u64>().ok()
}

pub fn initialize_wakeup_state() {
    if let Some(marker) = read_wakeup_marker() {
        LAST_WAKEUP_MARKER.store(marker, Ordering::Release);
    }
}

pub fn request_wakeup() {
    HIDE_REQUESTED.store(false, Ordering::Release);
    WINDOW_VISIBLE.store(true, Ordering::Release);
    WAKEUP_REQUESTED.store(true, Ordering::Release);
    let marker = write_wakeup_marker();
    LAST_WAKEUP_MARKER.store(marker, Ordering::Release);
}

/// Ask the UI thread to minimize the window (tray "Hide").
pub fn request_hide() {
    WAKEUP_REQUESTED.store(false, Ordering::Release);
    HIDE_REQUESTED.store(true, Ordering::Release);
}

/// Returns true once when the app should hide its window.
pub fn take_hide_request() -> bool {
    HIDE_REQUESTED.swap(false, Ordering::AcqRel)
}

pub fn set_window_visible(visible: bool) {
    WINDOW_VISIBLE.store(visible, Ordering::Release);
}

pub fn window_is_visible() -> bool {
    WINDOW_VISIBLE.load(Ordering::Acquire)
}

/// Record whether a window currently exists. A removed window means there is
/// no renderer that could be mid-frame.
pub fn set_window_alive(alive: bool) {
    WINDOW_ALIVE.store(alive, Ordering::Release);
}

pub fn window_is_alive() -> bool {
    WINDOW_ALIVE.load(Ordering::Acquire)
}

/// Ask the UI main thread to quit via its own event loop.
pub fn request_quit() {
    QUIT_REQUESTED.store(true, Ordering::Release);
}

/// Returns true once when the UI should quit the desktop application.
pub fn take_quit_request() -> bool {
    QUIT_REQUESTED.swap(false, Ordering::AcqRel)
}

pub fn toggle_window() {
    if window_is_visible() {
        request_hide();
    } else {
        request_wakeup();
    }
}

/// Returns true once when the app should reveal its window.
pub fn take_wakeup_request() -> bool {
    if WAKEUP_REQUESTED.swap(false, Ordering::AcqRel) {
        if let Some(marker) = read_wakeup_marker() {
            LAST_WAKEUP_MARKER.store(marker, Ordering::Release);
        }
        return true;
    }

    let marker = match read_wakeup_marker() {
        Some(marker) => marker,
        None => return false,
    };

    let last = LAST_WAKEUP_MARKER.load(Ordering::Acquire);
    if marker <= last {
        return false;
    }

    LAST_WAKEUP_MARKER.store(marker, Ordering::Release);
    true
}

pub fn start_wakeup_listener() {
    if WAKEUP_LISTENER_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }

    std::thread::Builder::new()
        .name("ipc-wakeup".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();

            if let Ok(runtime) = runtime {
                runtime.block_on(async move {
                    listen_for_wakeups().await;
                });
            }
        })
        .ok();
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
pub fn quit_application() {
    use std::sync::atomic::Ordering;

    crate::state::send_action(crate::controller::AppAction::Shutdown);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline
        && !crate::state::shutdown_complete().load(Ordering::Acquire)
    {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    // Tray callbacks can run on a non-UI thread. Calling `process::exit` there
    // while GPUI is mid-frame has crashed NVIDIA's GL driver, so ask the UI
    // thread to quit its own event loop. With no live window there is nothing
    // to render and exiting directly is safe.
    if window_is_alive() {
        request_quit();
    } else {
        std::process::exit(0);
    }
}

#[cfg(unix)]
pub async fn listen_for_wakeups() {
    use tokio::io::AsyncReadExt as _;
    use tokio::net::UnixListener;
    let connected_dir = connected_data_dir();
    let _ = std::fs::create_dir_all(&connected_dir);
    let socket_path = connected_dir.join("single_instance.sock");

    let _ = std::fs::remove_file(&socket_path);
    if let Ok(listener) = UnixListener::bind(&socket_path) {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buffer = [0u8; 32];
            let read = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                stream.read(&mut buffer),
            )
            .await
            .ok()
            .and_then(|result| result.ok())
            .unwrap_or(0);
            let command = &buffer[..read];
            if command.starts_with(b"QUIT") {
                crate::state::send_action(crate::controller::AppAction::Shutdown);
                let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
                while tokio::time::Instant::now() < deadline
                    && !crate::state::shutdown_complete().load(Ordering::Acquire)
                {
                    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                }
                request_quit();
            } else {
                request_wakeup();
            }
        }
    }
}

#[cfg(unix)]
pub fn send_wakeup_signal() {
    use std::os::unix::net::UnixStream;
    use std::time::Duration;
    request_wakeup();
    let socket_path = connected_data_dir().join("single_instance.sock");

    for _ in 0..10 {
        if let Ok(mut stream) = UnixStream::connect(&socket_path) {
            use std::io::Write;
            let _ = stream.write_all(b"WAKE");
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(windows)]
pub async fn listen_for_wakeups() {
    use tokio::net::windows::named_pipe::ServerOptions;
    const PIPE_NAME: &str = r"\\.\pipe\connected-desktop-single-instance";

    loop {
        let server = match ServerOptions::new().create(PIPE_NAME) {
            Ok(server) => server,
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                continue;
            }
        };

        if server.connect().await.is_ok() {
            request_wakeup();
        }
    }
}

#[cfg(windows)]
pub fn send_wakeup_signal() {
    use std::fs::OpenOptions;
    request_wakeup();
    std::thread::spawn(|| {
        use std::io::Write;
        use std::time::Duration;
        const PIPE_NAME: &str = r"\\.\pipe\connected-desktop-single-instance";
        for _ in 0..10 {
            if let Ok(mut file) = OpenOptions::new().write(true).open(PIPE_NAME) {
                let _ = file.write_all(b"WAKE");
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}
