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
pub struct NodeLock {
    _file: File,
    path: PathBuf,
    mode: AppMode,
}

impl NodeLock {
    pub fn acquire(mode: AppMode) -> Result<Self, NodeLockError> {
        Self::acquire_at(&node_lock_path(), mode)
    }

    pub fn acquire_at(path: &Path, mode: AppMode) -> Result<Self, NodeLockError> {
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
        let mut file = options.open(path).map_err(|source| NodeLockError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        match file.try_lock_exclusive() {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let mut holder = String::new();
                let _ = file.read_to_string(&mut holder);
                let holder = holder.trim();
                let holder = if holder.is_empty() {
                    "unknown process".to_string()
                } else {
                    holder.to_string()
                };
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

        Ok(Self {
            _file: file,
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

    /// Return true if another process currently holds the node lock at `path`.
    pub fn is_locked_at(path: &Path) -> bool {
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

pub fn graphical_session_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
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
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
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
