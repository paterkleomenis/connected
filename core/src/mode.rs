//! Desktop/Server mode selection and the shared per-user node lock.
//!
//! Connected can run either as a graphical desktop node or as the headless
//! server/CLI node. Both use the same protocol and machine, but they keep
//! separate identities, configuration, and transfer history. This module only
//! decides which mode should run and makes sure the two modes never hold the
//! network port at the same time.

use fs2::FileExt;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const ENV_MODE: &str = "CONNECTED_MODE";
pub const ENV_MODE_FILE: &str = "CONNECTED_MODE_FILE";
pub const ENV_NODE_LOCK: &str = "CONNECTED_NODE_LOCK";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Desktop,
    Server,
}

impl AppMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Server => "server",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "desktop" | "gui" => Some(Self::Desktop),
            "server" | "cli" | "headless" => Some(Self::Server),
            _ => None,
        }
    }
}

impl fmt::Display for AppMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for AppMode {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
            .ok_or_else(|| format!("unknown mode '{value}'; expected 'desktop' or 'server'"))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NodeLockError {
    #[error(
        "another Connected node is already running ({0}); Desktop and Server modes cannot run together"
    )]
    Busy(String),
    #[error("failed to lock Connected node lock file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Exclusive per-user lock shared by Desktop and Server modes.
///
/// The daemon uses this lock at its runtime directory lock path and Desktop
/// uses the default path returned by [`node_lock_path`]. On a normal Linux
/// user session both resolve to
/// `$XDG_RUNTIME_DIR/connected-node.lock`.
///
/// The legacy `connected-daemon.lock` file next to the primary lock is also
/// acquired/checked so upgrading from an older daemon that is still running
/// cannot accidentally allow Desktop and Server to run together.
pub struct NodeLock {
    _files: Vec<File>,
    path: PathBuf,
    mode: AppMode,
}

fn legacy_lock_path_for(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    let legacy = parent.join("connected-daemon.lock");
    (legacy != path).then_some(legacy)
}

fn open_lock_file(path: &Path) -> Result<File, NodeLockError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|source| NodeLockError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path).map_err(|source| NodeLockError::Io {
        path: path.to_path_buf(),
        source,
    })
}

fn read_file_holder(file: &mut File) -> String {
    let mut holder = String::new();
    let _ = file.seek(SeekFrom::Start(0));
    let _ = file.read_to_string(&mut holder);
    let holder = holder.trim();
    if holder.is_empty() {
        "unknown process".to_string()
    } else {
        holder.to_string()
    }
}

fn try_acquire_file(path: &Path, mode: AppMode) -> Result<File, NodeLockError> {
    let mut file = open_lock_file(path)?;
    match file.try_lock_exclusive() {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            let holder = read_file_holder(&mut file);
            return Err(NodeLockError::Busy(holder));
        }
        Err(source) => {
            return Err(NodeLockError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }

    let _ = file.set_len(0);
    let _ = file.seek(SeekFrom::Start(0));
    let _ = writeln!(file, "pid={} mode={}", std::process::id(), mode.as_str());
    let _ = file.flush();
    Ok(file)
}

impl NodeLock {
    pub fn acquire(mode: AppMode) -> Result<Self, NodeLockError> {
        Self::acquire_at(&node_lock_path(), mode)
    }

    pub fn acquire_at(path: &Path, mode: AppMode) -> Result<Self, NodeLockError> {
        let mut paths = Vec::new();
        if let Some(legacy) = legacy_lock_path_for(path) {
            paths.push(legacy);
        }
        paths.push(path.to_path_buf());

        let mut files = Vec::with_capacity(paths.len());
        for lock_path in paths {
            files.push(try_acquire_file(&lock_path, mode)?);
        }

        Ok(Self {
            _files: files,
            path: path.to_path_buf(),
            mode,
        })
    }

    pub fn mode(&self) -> AppMode {
        self.mode
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Return true if another process currently holds the node lock at `path`
    /// (including the legacy lock file used by older daemon versions).
    pub fn is_locked_at(path: &Path) -> bool {
        if single_file_is_locked(path) {
            return true;
        }
        legacy_lock_path_for(path).is_some_and(|legacy| single_file_is_locked(&legacy))
    }
}

fn single_file_is_locked(path: &Path) -> bool {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
    else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = fs2::FileExt::unlock(&file);
            false
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => true,
        Err(_) => false,
    }
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("connected")
}

pub fn mode_file_path() -> PathBuf {
    env_path(ENV_MODE_FILE).unwrap_or_else(|| config_dir().join("mode"))
}

/// Shared lock path for normal Desktop/Server runs.
///
/// This mirrors the daemon's default runtime directory so the daemon and
/// Desktop contend on the same file. Tests and custom deployments can override
/// it with `CONNECTED_NODE_LOCK` or the daemon's `--runtime-dir`.
pub fn node_lock_path() -> PathBuf {
    if let Some(path) = env_path(ENV_NODE_LOCK) {
        return path;
    }
    let runtime_dir = dirs::runtime_dir().unwrap_or_else(|| {
        let state_base = dirs::state_dir()
            .or_else(|| dirs::data_local_dir().map(|dir| dir.join("state")))
            .unwrap_or_else(|| {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".local/state")
            });
        state_base.join("connected-daemon").join("run")
    });
    runtime_dir.join("connected-node.lock")
}

pub fn desktop_ipc_socket() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("connected-desktop")
        .join("single_instance.sock")
}

pub fn desktop_autostart_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("autostart")
        .join("connected-desktop.desktop")
}

/// Marker written when switching to Server mode removed a working Desktop
/// autostart entry, so switching back to Desktop can restore it.
pub fn desktop_autostart_suspended_marker() -> PathBuf {
    config_dir().join("desktop-autostart-suspended")
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

#[cfg(target_os = "linux")]
fn wayland_display_path(display: &std::ffi::OsStr, runtime_dir: Option<&Path>) -> Option<PathBuf> {
    if display.is_empty() {
        return None;
    }
    let path = PathBuf::from(display);
    if path.is_absolute() {
        return Some(path);
    }
    runtime_dir.map(|base| base.join(path))
}

#[cfg(target_os = "linux")]
fn local_x11_display_number(display: &std::ffi::OsStr) -> Option<u32> {
    let display = display.to_str()?;
    // host:display, localhost:10, TCP-forwarded X11 etc. are not a local
    // desktop session.
    let local = display
        .strip_prefix("unix:")
        .or_else(|| display.strip_prefix(':'))?;
    local.split('.').next()?.parse().ok()
}

#[cfg(target_os = "linux")]
fn x11_socket_exists(number: u32) -> bool {
    let path = format!("/tmp/.X11-unix/X{number}");
    fs::metadata(path)
        .map(|metadata| {
            use std::os::unix::fs::FileTypeExt;
            metadata.file_type().is_socket()
        })
        .unwrap_or(false)
}

pub fn graphical_session_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").and_then(|value| {
            wayland_display_path(&value, dirs::runtime_dir().as_deref())
                .filter(|path| fs::metadata(path).is_ok())
        });
        if wayland.is_some() {
            return true;
        }
        std::env::var_os("DISPLAY")
            .as_deref()
            .and_then(local_x11_display_number)
            .is_some_and(x11_socket_exists)
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn resolve_mode(
    env_override: Option<AppMode>,
    saved: Option<AppMode>,
    graphical_session: bool,
) -> AppMode {
    if let Some(mode) = env_override {
        return mode;
    }
    if cfg!(target_os = "linux") && !graphical_session {
        return AppMode::Server;
    }
    saved.unwrap_or(AppMode::Desktop)
}

/// Resolve the mode for this launch.
///
/// Priority:
/// 1. `CONNECTED_MODE` environment override (desktop/server/cli)
/// 2. Linux without a graphical session always resolves to Server/CLI
/// 3. Saved preference from Settings / `connected mode`
/// 4. Desktop on graphical sessions, Server on headless Linux
pub fn detect_mode() -> AppMode {
    let env_override = std::env::var(ENV_MODE)
        .ok()
        .and_then(|value| AppMode::parse(&value));
    resolve_mode(env_override, saved_mode(), graphical_session_available())
}

pub fn saved_mode() -> Option<AppMode> {
    let raw = fs::read_to_string(mode_file_path()).ok()?;
    AppMode::parse(&raw)
}

pub fn save_mode(mode: AppMode) -> std::io::Result<()> {
    let path = mode_file_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, format!("{}\n", mode.as_str()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, &path)
}

pub fn clear_saved_mode() -> std::io::Result<()> {
    match fs::remove_file(mode_file_path()) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn node_lock_holder() -> Option<String> {
    node_lock_holder_at(&node_lock_path())
}

pub fn node_lock_holder_at(path: &Path) -> Option<String> {
    let read_trimmed = |candidate: &Path| {
        let raw = fs::read_to_string(candidate).ok()?;
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    };
    if single_file_is_locked(path)
        && let Some(holder) = read_trimmed(path)
    {
        return Some(holder);
    }
    if let Some(legacy) = legacy_lock_path_for(path)
        && single_file_is_locked(&legacy)
        && let Some(holder) = read_trimmed(&legacy)
    {
        return Some(holder);
    }
    read_trimmed(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_renders_modes() {
        assert_eq!(AppMode::parse("desktop"), Some(AppMode::Desktop));
        assert_eq!(AppMode::parse(" CLI "), Some(AppMode::Server));
        assert_eq!(AppMode::parse("headless"), Some(AppMode::Server));
        assert_eq!(AppMode::parse("other"), None);
        assert_eq!(AppMode::Server.to_string(), "server");
    }

    #[test]
    fn headless_linux_always_resolves_to_server_unless_overridden() {
        assert_eq!(resolve_mode(None, None, false), AppMode::Server);
        assert_eq!(
            resolve_mode(None, Some(AppMode::Desktop), false),
            AppMode::Server
        );
        assert_eq!(
            resolve_mode(Some(AppMode::Desktop), Some(AppMode::Server), false),
            AppMode::Desktop
        );
        assert_eq!(
            resolve_mode(None, Some(AppMode::Server), true),
            AppMode::Server
        );
        assert_eq!(
            resolve_mode(None, Some(AppMode::Desktop), true),
            AppMode::Desktop
        );
        assert_eq!(resolve_mode(None, None, true), AppMode::Desktop);
    }

    #[test]
    fn legacy_daemon_lock_blocks_new_node_lock() {
        let dir = std::env::temp_dir().join(format!(
            "connected-mode-legacy-lock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("connected-daemon.lock");
        let lock = try_acquire_file(&legacy, AppMode::Server).unwrap();

        let path = dir.join("connected-node.lock");
        let error = NodeLock::acquire_at(&path, AppMode::Desktop)
            .err()
            .expect("legacy daemon lock must block desktop");
        assert!(error.to_string().contains("already running"), "{error}");
        assert!(NodeLock::is_locked_at(&path));

        drop(lock);
        let acquired = NodeLock::acquire_at(&path, AppMode::Desktop).unwrap();
        assert_eq!(acquired.mode(), AppMode::Desktop);
        drop(acquired);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_graphical_session_requires_local_socket_candidates() {
        use std::ffi::OsStr;
        assert_eq!(local_x11_display_number(OsStr::new(":0")), Some(0));
        assert_eq!(local_x11_display_number(OsStr::new(":1.0")), Some(1));
        assert_eq!(local_x11_display_number(OsStr::new("unix:2.0")), Some(2));
        assert_eq!(local_x11_display_number(OsStr::new("localhost:10.0")), None);
        assert_eq!(local_x11_display_number(OsStr::new("192.168.1.5:0")), None);
        assert_eq!(local_x11_display_number(OsStr::new("garbage")), None);

        let runtime = Path::new("/run/user/1000");
        assert_eq!(
            wayland_display_path(OsStr::new("wayland-0"), Some(runtime)),
            Some(runtime.join("wayland-0"))
        );
        assert_eq!(
            wayland_display_path(OsStr::new("/tmp/wayland-test"), Some(runtime)),
            Some(PathBuf::from("/tmp/wayland-test"))
        );
        assert_eq!(wayland_display_path(OsStr::new(""), Some(runtime)), None);
        assert_eq!(wayland_display_path(OsStr::new("wayland-0"), None), None);
    }

    #[test]
    fn node_lock_is_exclusive_and_reports_holder() {
        let dir = std::env::temp_dir().join(format!(
            "connected-mode-lock-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("node.lock");

        let first = NodeLock::acquire_at(&path, AppMode::Desktop).unwrap();
        assert_eq!(first.mode(), AppMode::Desktop);
        assert!(NodeLock::is_locked_at(&path));

        let error = NodeLock::acquire_at(&path, AppMode::Server)
            .err()
            .expect("second lock must fail");
        let message = error.to_string();
        assert!(message.contains("already running"), "{message}");
        assert!(message.contains("mode=desktop"), "{message}");

        drop(first);
        assert!(!NodeLock::is_locked_at(&path));
        let second = NodeLock::acquire_at(&path, AppMode::Server).unwrap();
        assert_eq!(second.mode(), AppMode::Server);
        drop(second);
        let _ = fs::remove_dir_all(&dir);
    }
}
