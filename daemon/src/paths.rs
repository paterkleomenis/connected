//! Configuration, data, state, runtime, and socket path resolution.

use crate::config::{Config, load_config};
use anyhow::Result;
use std::path::{Path, PathBuf};

pub const ENV_CONFIG: &str = "CONNECTED_DAEMON_CONFIG";
pub const ENV_SOCKET: &str = "CONNECTED_DAEMON_SOCKET";
pub const ENV_DATA_DIR: &str = "CONNECTED_DAEMON_DATA_DIR";
pub const ENV_STATE_DIR: &str = "CONNECTED_DAEMON_STATE_DIR";
pub const ENV_RUNTIME_DIR: &str = "CONNECTED_DAEMON_RUNTIME_DIR";

/// Maximum safe `sun_path` length on Linux (108 bytes including the NUL).
#[cfg(unix)]
const MAX_UNIX_SOCKET_PATH: usize = 103;

#[derive(Debug, Clone, Default)]
pub struct RuntimeOverrides {
    pub config: Option<PathBuf>,
    pub socket: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct DaemonPaths {
    pub config_file: PathBuf,
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
    /// Keystore directory handed to core (identity.json, known_peers.json).
    pub core_storage: PathBuf,
    pub inbox: PathBuf,
    pub history_file: PathBuf,
    pub lock_file: PathBuf,
    pub socket_path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RuntimeContext {
    pub config: Config,
    pub paths: DaemonPaths,
    pub config_exists: bool,
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn default_config_file() -> PathBuf {
    let base = dirs::config_dir()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("connected-daemon").join("config.toml")
}

fn absolutize(path: PathBuf, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// Resolve the config file path from CLI override, environment, or defaults.
pub fn resolve_config_file(cli_override: Option<&Path>) -> PathBuf {
    let path = cli_override
        .map(PathBuf::from)
        .or_else(|| env_path(ENV_CONFIG))
        .unwrap_or_else(default_config_file);
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    absolutize(path, &base)
}

/// Resolve all paths and load/validate configuration. A missing config file
/// yields defaults; `socket` and other overrides follow CLI > env > config >
/// default precedence.
pub fn resolve_context(overrides: &RuntimeOverrides) -> Result<RuntimeContext> {
    let config_file = resolve_config_file(overrides.config.as_deref());
    let config_dir = config_file
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let config_exists = config_file.exists();
    let config = load_config(&config_file)?;

    let default_base = dirs::data_local_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/share")))
        .unwrap_or_else(|| config_dir.clone());
    let data_dir = overrides
        .data_dir
        .clone()
        .or_else(|| env_path(ENV_DATA_DIR))
        .unwrap_or_else(|| default_base.join("connected-daemon"));
    let data_dir = absolutize(data_dir, &config_dir);

    let state_base = dirs::state_dir().unwrap_or_else(|| data_dir.join("state"));
    let state_dir = overrides
        .state_dir
        .clone()
        .or_else(|| env_path(ENV_STATE_DIR))
        .unwrap_or_else(|| state_base.join("connected-daemon"));
    let state_dir = absolutize(state_dir, &config_dir);

    let runtime_dir = overrides
        .runtime_dir
        .clone()
        .or_else(|| env_path(ENV_RUNTIME_DIR))
        .or_else(dirs::runtime_dir)
        .unwrap_or_else(|| state_dir.join("run"));
    let runtime_dir = absolutize(runtime_dir, &config_dir);

    let config_socket = config
        .socket
        .as_ref()
        .map(|path| absolutize(path.clone(), &config_dir));
    let cli_base = std::env::current_dir().unwrap_or_else(|_| config_dir.clone());
    let socket_path = overrides
        .socket
        .clone()
        .map(|path| absolutize(path, &cli_base))
        .or_else(|| env_path(ENV_SOCKET).map(|path| absolutize(path, &cli_base)))
        .or(config_socket)
        .unwrap_or_else(|| runtime_dir.join("connected-daemon.sock"));

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if socket_path.as_os_str().as_bytes().len() > MAX_UNIX_SOCKET_PATH {
            anyhow::bail!(
                "socket path is too long for a Unix socket ({} bytes, maximum {}): {}; use --socket or {ENV_SOCKET} with a shorter path",
                socket_path.as_os_str().as_bytes().len(),
                MAX_UNIX_SOCKET_PATH,
                socket_path.display()
            );
        }
    }

    let inbox = config
        .inbox
        .as_ref()
        .map(|path| absolutize(path.clone(), &config_dir))
        .unwrap_or_else(|| data_dir.join("inbox"));

    let paths = DaemonPaths {
        config_file,
        config_dir,
        core_storage: data_dir.join("core"),
        inbox,
        history_file: state_dir.join("history.json"),
        lock_file: runtime_dir.join("connected-daemon.lock"),
        data_dir,
        state_dir,
        runtime_dir,
        socket_path,
    };

    Ok(RuntimeContext {
        config,
        paths,
        config_exists,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_config_paths_resolve_against_config_dir() {
        let temp = std::env::temp_dir().join(format!(
            "connected-daemon-paths-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let config = temp.join("config.toml");
        std::fs::write(&config, "inbox = \"incoming\"\nsocket = \"control.sock\"\n").unwrap();

        let context = resolve_context(&RuntimeOverrides {
            config: Some(config.clone()),
            socket: None,
            data_dir: Some(temp.join("data")),
            state_dir: Some(temp.join("state")),
            runtime_dir: Some(temp.join("run")),
        })
        .unwrap();

        assert_eq!(context.paths.inbox, temp.join("incoming"));
        assert_eq!(context.paths.socket_path, temp.join("control.sock"));
        assert_eq!(context.paths.core_storage, temp.join("data").join("core"));
        assert_eq!(
            context.paths.history_file,
            temp.join("state").join("history.json")
        );
        let _ = std::fs::remove_dir_all(&temp);
    }

    #[test]
    fn cli_socket_override_wins_over_config() {
        let temp = std::env::temp_dir().join(format!(
            "connected-daemon-paths-override-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&temp).unwrap();
        let config = temp.join("config.toml");
        std::fs::write(&config, "socket = \"config.sock\"\n").unwrap();
        let socket = temp.join("override.sock");

        let context = resolve_context(&RuntimeOverrides {
            config: Some(config),
            socket: Some(socket.clone()),
            data_dir: Some(temp.join("data")),
            state_dir: Some(temp.join("state")),
            runtime_dir: Some(temp.join("run")),
        })
        .unwrap();

        assert_eq!(context.paths.socket_path, socket);
        let _ = std::fs::remove_dir_all(&temp);
    }
}
